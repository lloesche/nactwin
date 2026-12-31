//! Core `VpuEngine` state machine implementing the i.MX6 `libvpu.so.4` lifecycle,
//! chip-like framebuffer ownership & B-frame delay, and all runtime ABI/safety checks.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::vec::Vec;

use crate::abi::*;
use crate::checks::{
    BUSY_FAULT_DELAY_MS, FaultMode, Policy, Rule, Violation, log_notice, report, sleep_ms,
};
use crate::decoder::{H264Decoder, StreamInfo, parse_sps};
use crate::memory::MemPool;

#[derive(Clone, Copy)]
struct RegisteredSlot {
    fb: FrameBuffer,
    /// Slot is held as a DPB reference (within the SPS `max_num_ref_frames` window).
    ref_held: bool,
    /// Slot holds a decoded picture waiting in the B-frame reorder queue for display.
    waiting_display: bool,
    /// Slot was handed out via `indexFrameDisplay` and awaits `vpu_DecClrDispFlag`.
    display_held: bool,
}

impl RegisteredSlot {
    fn is_free(&self) -> bool {
        !self.ref_held && !self.waiting_display && !self.display_held
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstancePhase {
    Opened,
    HeaderParsed,
    Registered,
}

/// Single state machine for an in-flight decode.
enum DecodeState {
    Idle,
    /// Decode finished internally, but caller has not yet polled `vpu_WaitForInt` or `vpu_IsBusy`.
    Busy(Box<DecOutputInfo>),
    /// `vpu_IsBusy()` has returned `1` once; caller must still call `vpu_WaitForInt` or poll
    /// `vpu_IsBusy()` again until it returns `0` before calling `vpu_DecGetOutputInfo`.
    Completing(Box<DecOutputInfo>),
    /// Caller observed `vpu_IsBusy() == 0` or `vpu_WaitForInt() == 0`; ready for `GetOutputInfo`.
    Ready(Box<DecOutputInfo>),
    /// `NAC_VPU_FAULT=hang`: stays busy until `vpu_DecUpdateBitstreamBuffer(0)` + `vpu_SWReset`.
    Hung,
}

impl DecodeState {
    fn is_in_flight(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    fn is_hung(&self) -> bool {
        matches!(self, Self::Hung)
    }
}

struct Instance {
    handle_id: usize,
    phase: InstancePhase,
    bs_phy: u32,
    bs_size: usize,
    ps_phy: u32,
    ps_size: usize,
    bs_write: usize,
    bs_read: usize,
    /// Access units queued by `vpu_DecUpdateBitstreamBuffer` (one AU per `StartOneFrame`).
    pending_aus: VecDeque<Vec<u8>>,
    pending_bytes: usize,
    eos: bool,
    esc_seq_init: bool,
    stream_info: Option<StreamInfo>,
    decoder: Option<H264Decoder>,
    slots: Vec<RegisteredSlot>,
    next_slot_hint: usize,
    /// FIFO of slots currently held as DPB references (capped at SPS `max_num_ref_frames`).
    ref_queue: VecDeque<usize>,
    /// Decode-order log of slots still waiting for display, used to reclaim slots of pictures
    /// that the decoder drops internally without ever emitting them.
    waiting_order: VecDeque<usize>,
    decode: DecodeState,
}

fn ranges_overlap(a: (u32, usize), b: (u32, usize)) -> bool {
    let a_start = u64::from(a.0);
    let a_end = a_start.saturating_add(a.1 as u64);
    let b_start = u64::from(b.0);
    let b_end = b_start.saturating_add(b.1 as u64);
    a_start < b_end && b_start < a_end
}

impl Instance {
    fn get_bitstream_buffer(&self) -> (u32, u32, u32) {
        let space =
            self.bs_size.saturating_sub(BITSTREAM_SPACE_RESERVE).saturating_sub(self.pending_bytes);
        let rd = self.bs_phy.wrapping_add(self.bs_read as u32);
        let wr = self.bs_phy.wrapping_add(self.bs_write as u32);
        (rd, wr, space as u32)
    }

    fn update_bitstream_buffer(&mut self, mem: &MemPool, size: i32) -> Result<RetCode, Violation> {
        if size < 0 {
            return Err(Violation::new(
                Rule::InvalidParam,
                RETCODE_INVALID_PARAM,
                format!("vpu_DecUpdateBitstreamBuffer called with negative size={size}"),
            ));
        }
        if size == 0 {
            self.eos = true;
            return Ok(RETCODE_SUCCESS);
        }
        let n = size as usize;
        let avail =
            self.bs_size.saturating_sub(BITSTREAM_SPACE_RESERVE).saturating_sub(self.pending_bytes);
        if n > avail {
            return Err(Violation::new(
                Rule::InvalidParam,
                RETCODE_INVALID_PARAM,
                format!("vpu_DecUpdateBitstreamBuffer size={n} exceeds free ring space {avail}"),
            ));
        }
        let Some(ring) = mem.resolve_slice(self.bs_phy, self.bs_size) else {
            return Ok(RETCODE_FAILURE);
        };
        let mut au = Vec::with_capacity(n);
        let first = n.min(self.bs_size - self.bs_write);
        au.extend_from_slice(&ring[self.bs_write..self.bs_write + first]);
        if first < n {
            au.extend_from_slice(&ring[..n - first]);
        }
        self.bs_write = (self.bs_write + n) % self.bs_size;
        self.pending_bytes += n;
        self.pending_aus.push_back(au);
        self.eos = false;
        Ok(RETCODE_SUCCESS)
    }

    fn get_initial_info(&mut self, out: &mut DecInitialInfo) -> Result<RetCode, Violation> {
        if self.phase != InstancePhase::Opened {
            return Err(Violation::new(
                Rule::InitialInfoCalledBefore,
                RETCODE_CALLED_BEFORE,
                "vpu_DecGetInitialInfo called more than once",
            ));
        }
        if !self.esc_seq_init {
            return Err(Violation::new(
                Rule::MissingEscSeqInit,
                RETCODE_WRONG_CALL_SEQUENCE,
                "vpu_DecGetInitialInfo called without vpu_DecSetEscSeqInit(1)",
            ));
        }
        *out = DecInitialInfo::default();
        let Some(info) = self.pending_aus.iter().find_map(|au| parse_sps(au)) else {
            out.errorcode = 1;
            return Ok(RETCODE_FAILURE);
        };
        if info.coded_width < MIN_PIC_DIM || info.coded_height < MIN_PIC_DIM {
            return Err(Violation::new(
                Rule::InvalidPicSize,
                RETCODE_INVALID_PIC_SIZE,
                format!(
                    "vpu_DecGetInitialInfo: picture {}x{} is smaller than 64px",
                    info.coded_width, info.coded_height
                ),
            ));
        }
        let Some(mut decoder) = H264Decoder::new(info) else {
            return Ok(RETCODE_FAILURE);
        };

        // Feed any leading header-only units (SPS/PPS/SEI without a VCL slice) to the decoder
        // now so the first StartOneFrame immediately decodes the first picture and a flush before
        // that Start does not lose parameter sets.
        while let Some(front) = self.pending_aus.front() {
            if crate::decoder::is_header_only_au(front) {
                let hdr = self.pending_aus.pop_front().expect("checked front");
                self.pending_bytes = self.pending_bytes.saturating_sub(hdr.len());
                self.bs_read = (self.bs_read + hdr.len()) % self.bs_size;
                let _ = decoder.decode_au(&hdr, 0);
            } else {
                break;
            }
        }

        out.pic_width = info.coded_width;
        out.pic_height = info.coded_height;
        out.frame_rate_res = info.fps_num;
        out.frame_rate_div = info.fps_den;
        out.pic_crop_rect = info.crop;
        out.min_frame_buffer_count = info.min_frame_buffer_count;
        out.frame_buf_delay = info.frame_buf_delay;
        out._always_one_50 = 1;
        out.interlace = info.interlace;
        out.errorcode = 0;

        self.stream_info = Some(info);
        self.decoder = Some(decoder);
        self.phase = InstancePhase::HeaderParsed;
        Ok(RETCODE_SUCCESS)
    }

    fn register_frame_buffer(
        &mut self,
        mem: &MemPool,
        bufs: &[FrameBuffer],
        stride: i32,
        buf_info: &mut DecBufInfo,
    ) -> Result<RetCode, Violation> {
        if self.phase != InstancePhase::HeaderParsed {
            return Err(Violation::new(
                Rule::WrongCallSequence,
                RETCODE_WRONG_CALL_SEQUENCE,
                "vpu_DecRegisterFrameBuffer called out of sequence",
            ));
        }
        let Some(info) = self.stream_info else {
            return Ok(RETCODE_WRONG_CALL_SEQUENCE);
        };
        if stride < info.coded_width || stride % 8 != 0 {
            return Err(Violation::new(
                Rule::InvalidStride,
                RETCODE_INVALID_STRIDE,
                format!(
                    "vpu_DecRegisterFrameBuffer: stride={stride} (width={}, must be >= width and multiple of 8)",
                    info.coded_width
                ),
            ));
        }
        if (bufs.len() as i32) < info.min_frame_buffer_count {
            return Err(Violation::new(
                Rule::InsufficientFrameBuffers,
                RETCODE_INSUFFICIENT_FRAME_BUFFERS,
                format!(
                    "vpu_DecRegisterFrameBuffer: num={} < minFrameBufferCount={}",
                    bufs.len(),
                    info.min_frame_buffer_count
                ),
            ));
        }
        if (bufs.len() as i32) < info.min_frame_buffer_count + 6 {
            log_notice(format_args!(
                "warning: registered {} framebuffers (< recommended min+6 = {})",
                bufs.len(),
                info.min_frame_buffer_count + 6
            ));
        }
        if buf_info.slice_save_buffer == 0
            || buf_info.slice_save_buffer_size < MIN_SAVE_BUF_SIZE
            || mem
                .resolve_mut(buf_info.slice_save_buffer, buf_info.slice_save_buffer_size as usize)
                .is_none()
        {
            return Err(Violation::new(
                Rule::InvalidFrameBuffer,
                RETCODE_INVALID_FRAME_BUFFER,
                format!(
                    "DecBufInfo.sliceSaveBuffer={:#x} size={:#x} must be allocated and >= 0x17e800",
                    buf_info.slice_save_buffer, buf_info.slice_save_buffer_size
                ),
            ));
        }

        let Some(y_bytes) = (stride as usize).checked_mul(info.coded_height as usize) else {
            return Err(Violation::new(
                Rule::InvalidStride,
                RETCODE_INVALID_STRIDE,
                format!("stride={stride} * height={} overflows", info.coded_height),
            ));
        };
        let uv_bytes = (stride as usize) * (info.coded_height as usize / 2);
        let mv_bytes = (info.coded_width as usize) * (info.coded_height as usize) / 4;

        let mut regions: Vec<(&'static str, u32, usize)> = Vec::with_capacity(3 + bufs.len() * 3);
        regions.push(("bitstreamBuffer", self.bs_phy, self.bs_size));
        regions.push(("psSaveBuffer", self.ps_phy, self.ps_size));
        regions.push((
            "sliceSaveBuffer",
            buf_info.slice_save_buffer,
            buf_info.slice_save_buffer_size as usize,
        ));

        let mut slots = Vec::with_capacity(bufs.len());
        for (i, fb) in bufs.iter().enumerate() {
            if fb.stride_y != stride || fb.stride_c != stride {
                return Err(Violation::new(
                    Rule::InvalidStride,
                    RETCODE_INVALID_STRIDE,
                    format!(
                        "FrameBuffer[{i}] strideY={} strideC={} != stride={stride}",
                        fb.stride_y, fb.stride_c
                    ),
                ));
            }
            if fb.buf_y == 0
                || fb.buf_cb == 0
                || fb.buf_mv_col == 0
                || mem.resolve_mut(fb.buf_y, y_bytes).is_none()
                || mem.resolve_mut(fb.buf_cb, uv_bytes).is_none()
                || mem.resolve_mut(fb.buf_mv_col, mv_bytes).is_none()
            {
                return Err(Violation::new(
                    Rule::InvalidFrameBuffer,
                    RETCODE_INVALID_FRAME_BUFFER,
                    format!(
                        "FrameBuffer[{i}] has invalid/unallocated bufY={:#x} bufCb={:#x} bufMvCol={:#x}",
                        fb.buf_y, fb.buf_cb, fb.buf_mv_col
                    ),
                ));
            }
            regions.push(("bufY", fb.buf_y, y_bytes));
            regions.push(("bufCb", fb.buf_cb, uv_bytes));
            regions.push(("bufMvCol", fb.buf_mv_col, mv_bytes));
            slots.push(RegisteredSlot {
                fb: *fb,
                ref_held: false,
                waiting_display: false,
                display_held: false,
            });
        }

        for a in 0..regions.len() {
            for b in (a + 1)..regions.len() {
                if ranges_overlap((regions[a].1, regions[a].2), (regions[b].1, regions[b].2)) {
                    return Err(Violation::new(
                        Rule::InvalidFrameBuffer,
                        RETCODE_INVALID_FRAME_BUFFER,
                        format!(
                            "overlapping VPU buffers: {} ({:#x}+{:#x}) and {} ({:#x}+{:#x})",
                            regions[a].0,
                            regions[a].1,
                            regions[a].2,
                            regions[b].0,
                            regions[b].1,
                            regions[b].2
                        ),
                    ));
                }
            }
        }

        if buf_info.max_dec_mb_num == 0 {
            buf_info.max_dec_mb_x = 120;
            buf_info.max_dec_mb_y = 68;
            buf_info.max_dec_mb_num = 120 * 68;
        }

        self.slots = slots;
        self.phase = InstancePhase::Registered;
        Ok(RETCODE_SUCCESS)
    }

    fn find_free_slot(&self) -> Option<usize> {
        let n = self.slots.len();
        (0..n).map(|k| (self.next_slot_hint + k) % n).find(|&i| self.slots[i].is_free())
    }

    fn write_frame_to_slot(
        &self,
        mem: &MemPool,
        idx: usize,
        frame: &crate::decoder::DecodedFrame,
        coded_h: usize,
    ) {
        let fb = self.slots[idx].fb;
        let stride_y = fb.stride_y as usize;
        let stride_c = fb.stride_c as usize;
        let w = (frame.width as usize).min(stride_y);
        let h = (frame.height as usize).min(coded_h);
        if let (Some(dst_y_ptr), Some(dst_cb_ptr)) = (
            mem.resolve_mut(fb.buf_y, stride_y * coded_h),
            mem.resolve_mut(fb.buf_cb, stride_c * (coded_h / 2)),
        ) {
            // SAFETY: pointers resolved within allocated buffers of sufficient length.
            unsafe {
                let dst_y = core::slice::from_raw_parts_mut(dst_y_ptr, stride_y * coded_h);
                let dst_cb = core::slice::from_raw_parts_mut(dst_cb_ptr, stride_c * (coded_h / 2));
                for row in 0..h {
                    let s = &frame.y[row * (frame.width as usize)..][..w];
                    dst_y[row * stride_y..][..w].copy_from_slice(s);
                }
                for row in 0..(h / 2) {
                    let s = &frame.uv[row * (frame.width as usize)..][..w];
                    dst_cb[row * stride_c..][..w].copy_from_slice(s);
                }
            }
        }
    }

    fn release_all_refs(&mut self) {
        while let Some(idx) = self.ref_queue.pop_front() {
            if let Some(s) = self.slots.get_mut(idx) {
                s.ref_held = false;
            }
        }
    }

    fn emit_display_frame(
        &mut self,
        mem: &MemPool,
        frame: &crate::decoder::DecodedFrame,
        info: StreamInfo,
        out: &mut DecOutputInfo,
    ) {
        let idx = frame.slot_idx;
        if idx < self.slots.len() {
            self.write_frame_to_slot(mem, idx, frame, info.coded_height as usize);
            self.slots[idx].waiting_display = false;
            self.slots[idx].display_held = true;
            if let Some(pos) = self.waiting_order.iter().position(|&s| s == idx) {
                self.waiting_order.remove(pos);
            }
            out.index_frame_display = idx as i32;
            out.pic_type = frame.pic_type;
            out.decoding_success = 1;
            out.dec_pic_width = info.coded_width;
            out.dec_pic_height = info.coded_height;
            out.dec_pic_crop = frame.crop;
        } else {
            out.index_frame_display = -3;
            out.decoding_success = 1;
        }
    }

    fn start_one_frame(&mut self, mem: &MemPool, fault: FaultMode) -> Result<RetCode, Violation> {
        if self.phase != InstancePhase::Registered || self.decode.is_in_flight() {
            return Err(Violation::new(
                Rule::WrongCallSequence,
                RETCODE_WRONG_CALL_SEQUENCE,
                "vpu_DecStartOneFrame called out of sequence or while busy",
            ));
        }
        if fault == FaultMode::Hang {
            self.decode = DecodeState::Hung;
            return Ok(RETCODE_SUCCESS);
        }
        if fault == FaultMode::Busy {
            // Hold the shared VPU lock briefly to simulate another process using the chip.
            sleep_ms(BUSY_FAULT_DELAY_MS);
        }

        let info = self.stream_info.expect("registered");
        let max_ref = info.max_num_ref_frames.max(0) as usize;
        let mut out = DecOutputInfo::default();

        if let Some(front_au) = self.pending_aus.front() {
            #[cfg(feature = "openh264")]
            let needs_slot = crate::decoder::au_has_vcl(front_au);
            #[cfg(not(feature = "openh264"))]
            let needs_slot = !front_au.is_empty() && !crate::decoder::is_header_only_au(front_au);

            let dec_slot = if needs_slot {
                let idx = self.find_free_slot().or_else(|| {
                    // Only reclaim an undisplayed slot if the caller has cleared EVERY displayed
                    // slot (so no caller leak is masked): this recovers slots of pictures the
                    // decoder dropped internally and will never emit.
                    if self.slots.iter().any(|s| s.display_held) {
                        return None;
                    }
                    let pos = self.waiting_order.iter().position(|&s| !self.slots[s].ref_held)?;
                    let stale = self.waiting_order.remove(pos)?;
                    self.slots[stale].waiting_display = false;
                    Some(stale)
                });
                let Some(idx) = idx else {
                    out.index_frame_display = -3;
                    out.index_frame_decoded = -1;
                    out.decoding_success = 1;
                    self.decode = DecodeState::Busy(Box::new(out));
                    return Ok(RETCODE_SUCCESS);
                };
                Some(idx)
            } else {
                None
            };

            let au = self.pending_aus.pop_front().expect("checked front");
            self.pending_bytes = self.pending_bytes.saturating_sub(au.len());
            self.bs_read = (self.bs_read + au.len()) % self.bs_size;

            let outcome =
                self.decoder.as_mut().expect("decoder").decode_au(&au, dec_slot.unwrap_or(0));
            out.num_of_err_mbs = outcome.err_mbs;

            if outcome.failed {
                out.decoding_success = 0;
                out.index_frame_display = -3;
                out.index_frame_decoded = -1;
                self.decode = DecodeState::Busy(Box::new(out));
                return Ok(RETCODE_SUCCESS);
            }

            if let Some(dec_idx) = dec_slot {
                self.next_slot_hint = (dec_idx + 1) % self.slots.len();
                self.slots[dec_idx].waiting_display = true;
                if max_ref > 0 {
                    self.slots[dec_idx].ref_held = true;
                    self.ref_queue.push_back(dec_idx);
                    if self.ref_queue.len() > max_ref
                        && let Some(evicted) = self.ref_queue.pop_front()
                    {
                        self.slots[evicted].ref_held = false;
                    }
                }
                self.waiting_order.push_back(dec_idx);
                // Reclaim any slot whose picture was dropped internally and never emitted
                // (H.264 DPB never holds more than 16 pending pictures).
                const MAX_H264_DPB: usize = 16;
                while self.waiting_order.len() > MAX_H264_DPB {
                    if let Some(stale) = self.waiting_order.pop_front() {
                        self.slots[stale].waiting_display = false;
                    }
                }
                out.index_frame_decoded = dec_idx as i32;
            } else {
                out.index_frame_decoded = -1;
            }

            if let Some(frame) = outcome.frame {
                self.emit_display_frame(mem, &frame, info, &mut out);
            } else {
                out.index_frame_display = -3;
                out.decoding_success = 1;
            }
        } else if self.eos {
            let outcome = self.decoder.as_mut().expect("decoder").flush_one();
            out.num_of_err_mbs = outcome.err_mbs;
            out.index_frame_decoded = -1;
            if outcome.failed {
                out.decoding_success = 0;
                out.index_frame_display = -3;
            } else if let Some(frame) = outcome.frame {
                self.emit_display_frame(mem, &frame, info, &mut out);
            } else {
                self.release_all_refs();
                self.waiting_order.clear();
                for s in &mut self.slots {
                    s.waiting_display = false;
                }
                out.index_frame_display = -1;
                out.decoding_success = 1;
            }
        } else {
            out.decoding_success = 0x10; // data ran out bit
            out.index_frame_display = -3;
            out.index_frame_decoded = -1;
        }

        self.decode = DecodeState::Busy(Box::new(out));
        Ok(RETCODE_SUCCESS)
    }

    fn get_output_info(&mut self, out: &mut DecOutputInfo) -> Result<RetCode, Violation> {
        match core::mem::replace(&mut self.decode, DecodeState::Idle) {
            DecodeState::Ready(info) => {
                *out = *info;
                Ok(RETCODE_SUCCESS)
            }
            DecodeState::Busy(info) => {
                self.decode = DecodeState::Busy(info);
                Err(Violation::new(
                    Rule::WrongCallSequence,
                    RETCODE_WRONG_CALL_SEQUENCE,
                    "vpu_DecGetOutputInfo called before vpu_WaitForInt / vpu_IsBusy",
                ))
            }
            DecodeState::Completing(info) => {
                self.decode = DecodeState::Completing(info);
                Err(Violation::new(
                    Rule::WrongCallSequence,
                    RETCODE_WRONG_CALL_SEQUENCE,
                    "vpu_DecGetOutputInfo called while vpu_IsBusy() still reported busy",
                ))
            }
            DecodeState::Hung => {
                self.decode = DecodeState::Hung;
                Err(Violation::new(
                    Rule::WrongCallSequence,
                    RETCODE_WRONG_CALL_SEQUENCE,
                    "vpu_DecGetOutputInfo called while decoder is hung",
                ))
            }
            DecodeState::Idle => Err(Violation::new(
                Rule::WrongCallSequence,
                RETCODE_WRONG_CALL_SEQUENCE,
                "vpu_DecGetOutputInfo called without completed vpu_DecStartOneFrame or after vpu_SWReset",
            )),
        }
    }

    fn clr_disp_flag(&mut self, index: i32) -> Result<RetCode, Violation> {
        if self.decode.is_in_flight() {
            return Err(Violation::new(
                Rule::ClrDispWhileBusy,
                RETCODE_WRONG_CALL_SEQUENCE,
                format!("vpu_DecClrDispFlag({index}) called while a frame decode is in flight"),
            ));
        }
        if index < 0 || (index as usize) >= self.slots.len() {
            return Err(Violation::new(
                Rule::ClrDispInvalidIndex,
                RETCODE_INVALID_PARAM,
                format!("vpu_DecClrDispFlag({index}) out of range (slots={})", self.slots.len()),
            ));
        }
        self.slots[index as usize].display_held = false;
        Ok(RETCODE_SUCCESS)
    }

    fn reset_decoder_state(&mut self) {
        self.pending_aus.clear();
        self.pending_bytes = 0;
        self.release_all_refs();
        self.waiting_order.clear();
        for s in &mut self.slots {
            s.waiting_display = false;
        }
        if let Some(dec) = self.decoder.as_mut() {
            dec.reset();
        }
    }

    fn sw_reset(&mut self) -> Result<RetCode, Violation> {
        if !self.eos {
            return Err(Violation::new(
                Rule::WrongCallSequence,
                RETCODE_WRONG_CALL_SEQUENCE,
                "vpu_SWReset called without vpu_DecUpdateBitstreamBuffer(0)",
            ));
        }
        self.decode = DecodeState::Idle;
        self.reset_decoder_state();
        self.bs_read = self.bs_write;
        self.eos = false;
        Ok(RETCODE_SUCCESS)
    }

    fn bit_buffer_flush(&mut self) -> Result<RetCode, Violation> {
        if self.decode.is_in_flight() {
            return Err(Violation::new(
                Rule::WrongCallSequence,
                RETCODE_WRONG_CALL_SEQUENCE,
                "vpu_DecBitBufferFlush called while a decode is in flight",
            ));
        }
        self.reset_decoder_state();
        self.bs_read = self.bs_write;
        self.eos = false;
        Ok(RETCODE_SUCCESS)
    }
}

pub struct VpuEngine {
    policy: Policy,
    initialized: bool,
    next_handle: usize,
    instance: Option<Instance>,
    pub mem: MemPool,
    pub last_rule: Option<Rule>,
}

impl VpuEngine {
    pub const fn new(policy: Policy) -> Self {
        Self {
            policy,
            initialized: false,
            next_handle: 1,
            instance: None,
            mem: MemPool::new(),
            last_rule: None,
        }
    }

    pub fn set_policy(&mut self, policy: Policy) {
        self.policy = policy;
    }

    /// Single reporting point for all ABI/safety violations.
    fn finish<T>(&mut self, res: Result<T, Violation>) -> Result<T, RetCode> {
        match res {
            Ok(v) => Ok(v),
            Err(v) => {
                self.last_rule = Some(v.rule);
                Err(report(self.policy, v.rule, format_args!("{}", v.msg), v.ret))
            }
        }
    }

    fn finish_rc(&mut self, res: Result<RetCode, Violation>) -> RetCode {
        self.finish(res).unwrap_or_else(|e| e)
    }

    pub fn fail_param(&mut self, msg: &'static str, ret: RetCode) -> RetCode {
        self.finish_rc(Err(Violation::new(Rule::InvalidParam, ret, msg)))
    }

    pub fn init(&mut self, refuse_process: bool) -> RetCode {
        if refuse_process {
            return RETCODE_FAILURE;
        }
        self.initialized = true;
        RETCODE_SUCCESS
    }

    pub fn uninit(&mut self) -> RetCode {
        let mut res = Ok(RETCODE_SUCCESS);
        if self.instance.is_some() {
            self.instance = None;
            res = Err(Violation::new(
                Rule::LeakedAtUninit,
                RETCODE_FAILURE,
                "vpu_UnInit called while decoder handle is still open",
            ));
        } else if self.mem.active_count() > 0 {
            let count = self.mem.active_count();
            res = Err(Violation::new(
                Rule::LeakedAtUninit,
                RETCODE_FAILURE,
                format!("vpu_UnInit called with {count} unfreed IOGetPhyMem allocation(s)"),
            ));
        }
        self.initialized = false;
        self.finish_rc(res)
    }

    pub fn get_version_info(&mut self, out: &mut VpuVersionInfo) -> RetCode {
        if !self.initialized {
            return self.finish_rc(Err(Violation::new(
                Rule::NotInitialized,
                RETCODE_NOT_INITIALIZED,
                "vpu_GetVersionInfo called before vpu_Init",
            )));
        }
        // Firmware 3.1.1, libvpu 5.4.35 (>= 5.4.16 normal drain procedure).
        out.fw_version = (3 << 12) | (1 << 8) | 1;
        out.api_version = (5 << 12) | (4 << 8) | 35;
        out.lib_version = (5 << 12) | (4 << 8) | 35;
        RETCODE_SUCCESS
    }

    pub fn io_get_phy_mem(&mut self, desc: &mut VpuMemDesc) -> RetCode {
        if desc.size <= 0 {
            return self.finish_rc(Err(Violation::new(
                Rule::InvalidParam,
                RETCODE_INVALID_PARAM,
                format!("IOGetPhyMem called with non-positive size {}", desc.size),
            )));
        }
        let Some((phy, _virt)) = self.mem.alloc(desc.size as usize) else {
            return RETCODE_FAILURE;
        };
        desc.phy_addr = phy;
        desc.cpu_addr = phy;
        desc.virt_uaddr = 0;
        RETCODE_SUCCESS
    }

    pub fn io_get_virt_mem(&mut self, desc: &mut VpuMemDesc) -> i32 {
        let Some(ptr) = self.mem.map_virt(desc.phy_addr) else {
            return self.finish_rc(Err(Violation::new(
                Rule::InvalidParam,
                RETCODE_FAILURE,
                format!("IOGetVirtMem called with unknown phy_addr {:#x}", desc.phy_addr),
            )));
        };
        desc.virt_uaddr = ptr as usize as u32;
        ptr as usize as i32
    }

    pub fn io_free_virt_mem(&mut self, desc: &mut VpuMemDesc) -> RetCode {
        if self.instance.is_some() {
            return self.finish_rc(Err(Violation::new(
                Rule::FreeWhileOpen,
                RETCODE_WRONG_CALL_SEQUENCE,
                format!("IOFreeVirtMem({:#x}) called before vpu_DecClose", desc.phy_addr),
            )));
        }
        if !self.mem.unmap_virt(desc.phy_addr) {
            return self.finish_rc(Err(Violation::new(
                Rule::InvalidParam,
                RETCODE_INVALID_PARAM,
                format!("IOFreeVirtMem called on unmapped phy_addr {:#x}", desc.phy_addr),
            )));
        }
        desc.virt_uaddr = 0;
        RETCODE_SUCCESS
    }

    pub fn io_free_phy_mem(&mut self, desc: &mut VpuMemDesc) -> RetCode {
        if self.instance.is_some() {
            return self.finish_rc(Err(Violation::new(
                Rule::FreeWhileOpen,
                RETCODE_WRONG_CALL_SEQUENCE,
                format!("IOFreePhyMem({:#x}) called before vpu_DecClose", desc.phy_addr),
            )));
        }
        if !self.mem.free(desc.phy_addr) {
            return self.finish_rc(Err(Violation::new(
                Rule::InvalidParam,
                RETCODE_INVALID_PARAM,
                format!("IOFreePhyMem called on unknown phy_addr {:#x}", desc.phy_addr),
            )));
        }
        desc.phy_addr = 0;
        desc.cpu_addr = 0;
        RETCODE_SUCCESS
    }

    fn validate_open_param(&self, param: &DecOpenParam) -> Result<(), Violation> {
        if !self.initialized {
            return Err(Violation::new(
                Rule::NotInitialized,
                RETCODE_NOT_INITIALIZED,
                "vpu_DecOpen called before vpu_Init",
            ));
        }
        if self.instance.is_some() {
            return Err(Violation::new(
                Rule::InvalidParam,
                RETCODE_FAILURE,
                "vpu_DecOpen: a decoder instance is already open",
            ));
        }
        if param.bitstream_format != STD_AVC {
            return Err(Violation::new(
                Rule::InvalidOpenParam,
                RETCODE_INVALID_PARAM,
                format!(
                    "DecOpenParam.bitstreamFormat={} (expected STD_AVC=2)",
                    param.bitstream_format
                ),
            ));
        }
        if param.bitstream_buffer == 0 || !param.bitstream_buffer.is_multiple_of(512) {
            return Err(Violation::new(
                Rule::InvalidOpenParam,
                RETCODE_INVALID_PARAM,
                format!(
                    "DecOpenParam.bitstreamBuffer={:#x} must be non-zero and 512-byte aligned",
                    param.bitstream_buffer
                ),
            ));
        }
        if param.bitstream_buffer_size <= BITSTREAM_SPACE_RESERVE as i32
            || param.bitstream_buffer_size > MAX_BITSTREAM_BUF_SIZE
            || param.bitstream_buffer_size % 1024 != 0
            || self
                .mem
                .resolve_mut(param.bitstream_buffer, param.bitstream_buffer_size as usize)
                .is_none()
        {
            return Err(Violation::new(
                Rule::InvalidOpenParam,
                RETCODE_INVALID_PARAM,
                format!(
                    "DecOpenParam.bitstreamBufferSize={:#x} must be allocated, <= 0xfffc00, and a multiple of 1024",
                    param.bitstream_buffer_size
                ),
            ));
        }
        if param.file_play_enable != 0 {
            return Err(Violation::new(
                Rule::InvalidOpenParam,
                RETCODE_INVALID_PARAM,
                format!(
                    "DecOpenParam.filePlayEnable={} must be 0 on i.MX6",
                    param.file_play_enable
                ),
            ));
        }
        if param.chroma_interleave != 1 {
            return Err(Violation::new(
                Rule::InvalidOpenParam,
                RETCODE_INVALID_PARAM,
                format!(
                    "DecOpenParam.chromaInterleave={} (expected 1 for NV12)",
                    param.chroma_interleave
                ),
            ));
        }
        if param.map_type != 0 || param.tiled2_linear_enable != 0 {
            return Err(Violation::new(
                Rule::InvalidOpenParam,
                RETCODE_INVALID_PARAM,
                format!(
                    "DecOpenParam.mapType={} tiled2LinearEnable={} (expected 0/0 linear)",
                    param.map_type, param.tiled2_linear_enable
                ),
            ));
        }
        if param.bitstream_mode != BS_MODE_PIC_END {
            return Err(Violation::new(
                Rule::InvalidOpenParam,
                RETCODE_INVALID_PARAM,
                format!(
                    "DecOpenParam.bitstreamMode={} (expected BS_MODE_PIC_END=1)",
                    param.bitstream_mode
                ),
            ));
        }
        if param.ps_save_buffer == 0
            || param.ps_save_buffer_size < MIN_SAVE_BUF_SIZE
            || self
                .mem
                .resolve_mut(param.ps_save_buffer, param.ps_save_buffer_size as usize)
                .is_none()
        {
            return Err(Violation::new(
                Rule::InvalidOpenParam,
                RETCODE_INVALID_PARAM,
                format!(
                    "DecOpenParam.psSaveBuffer={:#x} size={:#x} must be allocated and >= 0x17e800",
                    param.ps_save_buffer, param.ps_save_buffer_size
                ),
            ));
        }
        if ranges_overlap(
            (param.bitstream_buffer, param.bitstream_buffer_size as usize),
            (param.ps_save_buffer, param.ps_save_buffer_size as usize),
        ) {
            return Err(Violation::new(
                Rule::InvalidOpenParam,
                RETCODE_INVALID_PARAM,
                "DecOpenParam: bitstreamBuffer and psSaveBuffer overlap",
            ));
        }
        Ok(())
    }

    pub fn dec_open(&mut self, param: &DecOpenParam) -> Result<usize, RetCode> {
        let res = self.validate_open_param(param);
        self.finish(res)?;
        let id = self.next_handle;
        self.next_handle = self.next_handle.wrapping_add(1).max(1);
        self.instance = Some(Instance {
            handle_id: id,
            phase: InstancePhase::Opened,
            bs_phy: param.bitstream_buffer,
            bs_size: param.bitstream_buffer_size as usize,
            ps_phy: param.ps_save_buffer,
            ps_size: param.ps_save_buffer_size as usize,
            bs_write: 0,
            bs_read: 0,
            pending_aus: VecDeque::new(),
            pending_bytes: 0,
            eos: false,
            esc_seq_init: false,
            stream_info: None,
            decoder: None,
            slots: Vec::new(),
            next_slot_hint: 0,
            ref_queue: VecDeque::new(),
            waiting_order: VecDeque::new(),
            decode: DecodeState::Idle,
        });
        Ok(id)
    }

    fn with_inst<R>(
        &mut self,
        handle_id: usize,
        f: impl FnOnce(&mut Instance, &MemPool, FaultMode) -> Result<R, Violation>,
    ) -> Result<R, RetCode> {
        let fault = self.policy.fault;
        let res = if !self.initialized {
            Err(Violation::new(
                Rule::NotInitialized,
                RETCODE_NOT_INITIALIZED,
                "vpu call before vpu_Init",
            ))
        } else if let Some(inst) = self.instance.as_mut().filter(|i| i.handle_id == handle_id) {
            f(inst, &self.mem, fault)
        } else {
            Err(Violation::new(
                Rule::InvalidParam,
                RETCODE_INVALID_PARAM,
                format!("invalid DecHandle {handle_id}"),
            ))
        };
        self.finish(res)
    }

    fn with_inst_rc(
        &mut self,
        handle_id: usize,
        f: impl FnOnce(&mut Instance, &MemPool, FaultMode) -> Result<RetCode, Violation>,
    ) -> RetCode {
        self.with_inst(handle_id, f).unwrap_or_else(|e| e)
    }

    pub fn dec_set_esc_seq_init(&mut self, handle_id: usize, escape: i32) -> RetCode {
        self.with_inst_rc(handle_id, |inst, _, _| {
            inst.esc_seq_init = escape != 0;
            Ok(RETCODE_SUCCESS)
        })
    }

    pub fn dec_get_bitstream_buffer(
        &mut self,
        handle_id: usize,
    ) -> Result<(u32, u32, u32), RetCode> {
        self.with_inst(handle_id, |inst, _, _| Ok(inst.get_bitstream_buffer()))
    }

    pub fn dec_update_bitstream_buffer(&mut self, handle_id: usize, size: i32) -> RetCode {
        self.with_inst_rc(handle_id, |inst, mem, _| inst.update_bitstream_buffer(mem, size))
    }

    pub fn dec_get_initial_info(&mut self, handle_id: usize, out: &mut DecInitialInfo) -> RetCode {
        self.with_inst_rc(handle_id, |inst, _, _| inst.get_initial_info(out))
    }

    pub fn dec_register_frame_buffer(
        &mut self,
        handle_id: usize,
        bufs: &[FrameBuffer],
        stride: i32,
        buf_info: &mut DecBufInfo,
    ) -> RetCode {
        self.with_inst_rc(handle_id, |inst, mem, _| {
            inst.register_frame_buffer(mem, bufs, stride, buf_info)
        })
    }

    pub fn dec_start_one_frame(&mut self, handle_id: usize) -> RetCode {
        self.with_inst_rc(handle_id, |inst, mem, fault| inst.start_one_frame(mem, fault))
    }

    pub fn is_hung(&self) -> bool {
        self.instance.as_ref().is_some_and(|i| i.decode.is_hung())
    }

    pub fn wait_for_int_step(&mut self) -> bool {
        let Some(inst) = self.instance.as_mut() else {
            return false;
        };
        match core::mem::replace(&mut inst.decode, DecodeState::Idle) {
            DecodeState::Hung => {
                inst.decode = DecodeState::Hung;
                true
            }
            DecodeState::Busy(info) | DecodeState::Completing(info) => {
                inst.decode = DecodeState::Ready(info);
                false
            }
            other => {
                inst.decode = other;
                false
            }
        }
    }

    pub fn is_busy(&mut self) -> i32 {
        let Some(inst) = self.instance.as_mut() else {
            return 0;
        };
        match core::mem::replace(&mut inst.decode, DecodeState::Idle) {
            DecodeState::Hung => {
                inst.decode = DecodeState::Hung;
                1
            }
            DecodeState::Busy(info) => {
                inst.decode = DecodeState::Completing(info);
                1
            }
            DecodeState::Completing(info) => {
                inst.decode = DecodeState::Ready(info);
                0
            }
            other => {
                inst.decode = other;
                0
            }
        }
    }

    pub fn dec_get_output_info(&mut self, handle_id: usize, out: &mut DecOutputInfo) -> RetCode {
        self.with_inst_rc(handle_id, |inst, _, _| inst.get_output_info(out))
    }

    pub fn dec_clr_disp_flag(&mut self, handle_id: usize, index: i32) -> RetCode {
        self.with_inst_rc(handle_id, |inst, _, _| inst.clr_disp_flag(index))
    }

    pub fn dec_bit_buffer_flush(&mut self, handle_id: usize) -> RetCode {
        self.with_inst_rc(handle_id, |inst, _, _| inst.bit_buffer_flush())
    }

    pub fn dec_give_command(&mut self, handle_id: usize, _cmd: i32) -> RetCode {
        self.with_inst_rc(handle_id, |_, _, _| Ok(RETCODE_SUCCESS))
    }

    pub fn sw_reset(&mut self, handle_id: usize) -> RetCode {
        self.with_inst_rc(handle_id, |inst, _, _| inst.sw_reset())
    }

    pub fn dec_close(&mut self, handle_id: usize) -> RetCode {
        let res = self.with_inst(handle_id, |inst, _, _| {
            if inst.decode.is_in_flight() {
                return Err(Violation::new(
                    Rule::CloseWhileBusy,
                    RETCODE_FRAME_NOT_COMPLETE,
                    "vpu_DecClose called while a frame decode is still in flight",
                ));
            }
            Ok(RETCODE_SUCCESS)
        });
        match res {
            Ok(RETCODE_SUCCESS) => {
                self.instance = None;
                RETCODE_SUCCESS
            }
            Ok(rc) | Err(rc) => rc,
        }
    }
}
