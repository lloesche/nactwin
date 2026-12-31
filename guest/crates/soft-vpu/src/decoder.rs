//! Single concrete H.264 decoder (`H264Decoder`), plus a minimal Annex-B SPS parser.
//!
//! When built with `--features openh264`, decodes real H.264 streams on 1 thread via OpenH264
//! (`openh264/shim.cpp`). In default builds (used by `make check` and CI without OpenH264),
//! uses a deterministic synthetic decoder that honours SPS dimensions/crops and B-frame reorder
//! delay so all ABI, buffer-lease, and state-machine tests run without the external codec.

use alloc::vec::Vec;

use crate::abi::RectCrop;

/// Parsed H.264 sequence header parameters needed for `DecInitialInfo`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    pub coded_width: i32,
    pub coded_height: i32,
    pub crop: RectCrop,
    pub max_num_ref_frames: i32,
    pub min_frame_buffer_count: i32,
    pub frame_buf_delay: i32,
    pub interlace: i32,
    pub fps_num: u32,
    pub fps_den: u32,
}

/// One decoded picture ready to be written into a registered NV12 framebuffer slot.
pub struct DecodedFrame {
    /// Registered framebuffer slot index assigned when this picture was decoded.
    pub slot_idx: usize,
    pub width: i32,
    pub height: i32,
    pub crop: RectCrop,
    pub pic_type: i32,
    pub y: Vec<u8>,
    pub uv: Vec<u8>,
}

/// Returns `true` if `data` starts with an Annex-B start code (3- or 4-byte) and contains no VCL
/// slice NAL unit (i.e. a header-only SPS/PPS/SEI/AUD unit).
pub fn is_header_only_au(data: &[u8]) -> bool {
    let has_start_code = (data.len() >= 4 && data[0..3] == [0, 0, 1])
        || (data.len() >= 5 && data[0..4] == [0, 0, 0, 1]);
    has_start_code && !au_has_vcl(data)
}

/// Returns `true` if the Annex-B access unit contains at least one VCL NAL unit (slice, types 1–5).
pub fn au_has_vcl(data: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < data.len() {
        let sc = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 4 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };
        let nal_type = data[i + sc] & 0x1f;
        if (1..=5).contains(&nal_type) {
            return true;
        }
        i += sc + 1;
    }
    false
}

/// Finds and parses the first H.264 SPS NAL unit (type 7) in an Annex-B bitstream.
pub fn parse_sps(data: &[u8]) -> Option<StreamInfo> {
    let mut i = 0;
    while i + 4 < data.len() {
        let sc = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 4 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };
        let nal_start = i + sc;
        let mut nal_end = data.len();
        let mut j = nal_start + 1;
        while j + 3 <= data.len() {
            if data[j] == 0
                && data[j + 1] == 0
                && (data[j + 2] == 1
                    || (j + 3 < data.len() && data[j + 2] == 0 && data[j + 3] == 1))
            {
                nal_end = j;
                break;
            }
            j += 1;
        }
        if nal_start < nal_end && (data[nal_start] & 0x1f) == 7 {
            let rbsp = nal_to_rbsp(&data[nal_start + 1..nal_end]);
            if let Some(info) = parse_sps_rbsp(&rbsp) {
                return Some(info);
            }
        }
        i = nal_end;
    }
    None
}

fn nal_to_rbsp(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0u8;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        out.push(b);
        zeros = if b == 0 { zeros.saturating_add(1) } else { 0 };
    }
    out
}

struct BitReader<'a> {
    buf: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, bit: 0 }
    }

    fn read_bits(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.buf.get(self.bit / 8)?;
            let shift = 7 - (self.bit % 8);
            v = (v << 1) | u32::from((byte >> shift) & 1);
            self.bit += 1;
        }
        Some(v)
    }

    fn read_ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        while self.read_bits(1)? == 0 {
            zeros += 1;
            if zeros > 30 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        let suffix = self.read_bits(zeros)?;
        Some((1u32 << zeros) - 1 + suffix)
    }

    fn read_se(&mut self) -> Option<i32> {
        let v = self.read_ue()?;
        let mag = v.div_ceil(2) as i32;
        Some(if v % 2 == 1 { mag } else { -mag })
    }
}

fn skip_scaling_list(br: &mut BitReader<'_>, size: usize) -> Option<()> {
    let mut last = 8i32;
    let mut next = 8i32;
    for _ in 0..size {
        if next != 0 {
            let delta = br.read_se()?;
            next = (last + delta + 256) % 256;
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

fn parse_sps_rbsp(rbsp: &[u8]) -> Option<StreamInfo> {
    let mut br = BitReader::new(rbsp);
    let profile_idc = br.read_bits(8)?;
    let _constraints = br.read_bits(8)?;
    let _level_idc = br.read_bits(8)?;
    let _sps_id = br.read_ue()?;

    let mut chroma_format_idc = 1u32;
    if matches!(profile_idc, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134) {
        chroma_format_idc = br.read_ue()?;
        if chroma_format_idc == 3 {
            let _separate_colour_plane = br.read_bits(1)?;
        }
        let _bit_depth_luma = br.read_ue()?;
        let _bit_depth_chroma = br.read_ue()?;
        let _qpprime = br.read_bits(1)?;
        if br.read_bits(1)? != 0 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..count {
                if br.read_bits(1)? != 0 {
                    skip_scaling_list(&mut br, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }

    let _log2_max_frame_num = br.read_ue()?;
    let poc_type = br.read_ue()?;
    if poc_type == 0 {
        let _log2_max_poc = br.read_ue()?;
    } else if poc_type == 1 {
        let _delta_pic_order = br.read_bits(1)?;
        let _off_non_ref = br.read_se()?;
        let _off_top_bot = br.read_se()?;
        let n = br.read_ue()?;
        for _ in 0..n {
            let _ = br.read_se()?;
        }
    }

    let max_num_ref_frames = br.read_ue()?.min(16) as i32;
    let _gaps_allowed = br.read_bits(1)?;
    let width_mbs = br.read_ue()?.checked_add(1)?;
    let height_map_units = br.read_ue()?.checked_add(1)?;
    let frame_mbs_only = br.read_bits(1)?;
    if frame_mbs_only == 0 {
        let _mb_adaptive = br.read_bits(1)?;
    }
    let _direct_8x8 = br.read_bits(1)?;

    let coded_width = i32::try_from(width_mbs.checked_mul(16)?).ok()?;
    let coded_height =
        i32::try_from(height_map_units.checked_mul(16)?.checked_mul(2 - frame_mbs_only)?).ok()?;

    let mut crop =
        RectCrop { left: 0, top: 0, right: coded_width as u32, bottom: coded_height as u32 };
    if br.read_bits(1)? != 0 {
        let cl = br.read_ue()?;
        let cr = br.read_ue()?;
        let ct = br.read_ue()?;
        let cb = br.read_ue()?;
        let (sub_w, sub_h) = match chroma_format_idc {
            0 => (1, 1),
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        let unit_x = sub_w;
        let unit_y = sub_h * (2 - frame_mbs_only);
        crop.left = cl.checked_mul(unit_x)?;
        crop.top = ct.checked_mul(unit_y)?;
        crop.right = (coded_width as u32).saturating_sub(cr.checked_mul(unit_x)?);
        crop.bottom = (coded_height as u32).saturating_sub(cb.checked_mul(unit_y)?);
    }

    // Default VUI timing & reorder delay.
    let mut fps_num = 25u32;
    let mut fps_den = 1u32;
    let mut reorder = if max_num_ref_frames >= 2 { 2 } else { 0 };
    if br.read_bits(1) == Some(1) {
        // VUI parameters: parse timing_info if present, ignore rest on EOF.
        if let Some(1) = br.read_bits(1)
            && br.read_bits(8) == Some(255)
        {
            let _ = br.read_bits(32);
        }
        if let Some(1) = br.read_bits(1) {
            let _ = br.read_bits(1);
        }
        if let Some(1) = br.read_bits(1) {
            let _ = br.read_bits(4);
            if let Some(1) = br.read_bits(1) {
                let _ = br.read_bits(24);
            }
        }
        if let Some(1) = br.read_bits(1) {
            let _ = br.read_ue();
            let _ = br.read_ue();
        }
        if let Some(1) = br.read_bits(1)
            && let (Some(num_units), Some(time_scale), Some(_fixed)) =
                (br.read_bits(32), br.read_bits(32), br.read_bits(1))
            && num_units > 0
            && time_scale > 0
        {
            fps_num = time_scale;
            fps_den = num_units.saturating_mul(2);
        }
        // If bitstream_restriction_flag is later, default reorder=2 for multi-ref streams is safe.
        if profile_idc == 66 {
            reorder = 0; // Baseline has no B-frames.
        }
    } else if profile_idc == 66 {
        reorder = 0;
    }

    let min_frame_buffer_count = (max_num_ref_frames + 2).max(4);
    Some(StreamInfo {
        coded_width,
        coded_height,
        crop,
        max_num_ref_frames,
        min_frame_buffer_count,
        frame_buf_delay: reorder,
        interlace: if frame_mbs_only == 0 { 1 } else { 0 },
        fps_num,
        fps_den,
    })
}

/// Source I420 planes.
pub struct I420Src<'a> {
    pub y: &'a [u8],
    pub y_stride: usize,
    pub u: &'a [u8],
    pub v: &'a [u8],
    pub uv_stride: usize,
    pub width: usize,
    pub height: usize,
}

/// Destination linear NV12 planes.
pub struct Nv12Dst<'a> {
    pub y: &'a mut [u8],
    pub y_stride: usize,
    pub uv: &'a mut [u8],
    pub uv_stride: usize,
}

/// Copies an I420 frame into a linear NV12 framebuffer.
pub fn i420_to_nv12(src: &I420Src<'_>, dst: &mut Nv12Dst<'_>) {
    for row in 0..src.height {
        let s = &src.y[row * src.y_stride..row * src.y_stride + src.width];
        let d = &mut dst.y[row * dst.y_stride..row * dst.y_stride + src.width];
        d.copy_from_slice(s);
    }
    let ch = src.height / 2;
    let cw = src.width / 2;
    for row in 0..ch {
        let u_row = &src.u[row * src.uv_stride..row * src.uv_stride + cw];
        let v_row = &src.v[row * src.uv_stride..row * src.uv_stride + cw];
        let d_row = &mut dst.uv[row * dst.uv_stride..row * dst.uv_stride + cw * 2];
        for col in 0..cw {
            d_row[col * 2] = u_row[col];
            d_row[col * 2 + 1] = v_row[col];
        }
    }
}

/// Result of decoding one access unit or flushing one delayed picture.
pub struct DecodeOutcome {
    pub frame: Option<DecodedFrame>,
    /// Non-zero when OpenH264 reported a bitstream/reference/parameter-set error.
    pub err_mbs: i32,
    /// `true` when decoding failed (no valid picture decoded).
    pub failed: bool,
}

#[cfg(feature = "openh264")]
mod imp {
    use alloc::vec;
    use core::ffi::{c_int, c_void};

    use super::{DecodeOutcome, DecodedFrame, I420Src, Nv12Dst, StreamInfo};
    use crate::abi::RectCrop;
    use crate::checks::log_notice;

    /// OpenH264 `dsFramePending` bit (0x01): delayed output, not an error.
    const DS_FRAME_PENDING: u32 = 0x01;

    #[repr(C)]
    struct OpenH264Frame {
        y: *const u8,
        u: *const u8,
        v: *const u8,
        width: c_int,
        height: c_int,
        stride_y: c_int,
        stride_uv: c_int,
        decoding_state: c_int,
        slot_tag: u64,
    }

    unsafe extern "C" {
        fn openh264_shim_create() -> *mut c_void;
        fn openh264_shim_destroy(ctx: *mut c_void);
        fn openh264_shim_decode(
            ctx: *mut c_void,
            data: *const u8,
            len: c_int,
            slot_tag: u64,
            out: *mut OpenH264Frame,
        ) -> c_int;
        fn openh264_shim_flush(ctx: *mut c_void, out: *mut OpenH264Frame) -> c_int;
        fn openh264_shim_reset(ctx: *mut c_void);
    }

    pub struct H264Decoder {
        ctx: *mut c_void,
    }

    // SAFETY: `H264Decoder` is only accessed under the global VPU lock.
    unsafe impl Send for H264Decoder {}

    impl H264Decoder {
        pub fn new(_info: StreamInfo) -> Option<Self> {
            // SAFETY: creates a single-threaded OpenH264 decoder handle.
            let ctx = unsafe { openh264_shim_create() };
            if ctx.is_null() {
                return None;
            }
            Some(Self { ctx })
        }

        pub fn decode_au(&mut self, au: &[u8], slot_idx: usize) -> DecodeOutcome {
            let mut f = OpenH264Frame {
                y: core::ptr::null(),
                u: core::ptr::null(),
                v: core::ptr::null(),
                width: 0,
                height: 0,
                stride_y: 0,
                stride_uv: 0,
                decoding_state: 0,
                slot_tag: 0,
            };
            // SAFETY: `ctx` is live and `au` is valid for `au.len()` bytes.
            let rc = unsafe {
                openh264_shim_decode(
                    self.ctx,
                    au.as_ptr(),
                    au.len() as c_int,
                    slot_idx as u64,
                    &mut f,
                )
            };
            self.extract(rc, &f)
        }

        pub fn flush_one(&mut self) -> DecodeOutcome {
            let mut f = OpenH264Frame {
                y: core::ptr::null(),
                u: core::ptr::null(),
                v: core::ptr::null(),
                width: 0,
                height: 0,
                stride_y: 0,
                stride_uv: 0,
                decoding_state: 0,
                slot_tag: 0,
            };
            // SAFETY: `ctx` is live.
            let rc = unsafe { openh264_shim_flush(self.ctx, &mut f) };
            self.extract(rc, &f)
        }

        pub fn reset(&mut self) {
            if !self.ctx.is_null() {
                // SAFETY: `ctx` is live.
                unsafe { openh264_shim_reset(self.ctx) };
            }
        }

        fn extract(&self, rc: c_int, f: &OpenH264Frame) -> DecodeOutcome {
            if rc < 0 {
                log_notice(format_args!("openh264 shim returned error {rc}"));
                return DecodeOutcome { frame: None, err_mbs: 1, failed: true };
            }
            let err_bits = (f.decoding_state as u32) & !DS_FRAME_PENDING;
            let has_err = err_bits != 0;
            if has_err {
                log_notice(format_args!(
                    "openh264 decode error state={:#x} (buffer_status={rc})",
                    f.decoding_state
                ));
            }
            if rc == 0
                || f.y.is_null()
                || f.u.is_null()
                || f.v.is_null()
                || f.width <= 0
                || f.height <= 0
                || f.stride_y < f.width
                || f.stride_uv < f.width / 2
            {
                return DecodeOutcome { frame: None, err_mbs: i32::from(has_err), failed: has_err };
            }
            let w = f.width as usize;
            let h = f.height as usize;
            let sy = f.stride_y as usize;
            let suv = f.stride_uv as usize;
            let mut y_buf = vec![0u8; w * h];
            let mut uv_buf = vec![0u8; w * (h / 2)];
            // SAFETY: OpenH264 owns valid Y, U, V planes until the next decode/destroy call,
            // and stride bounds were checked above.
            let (src_y, src_u, src_v) = unsafe {
                (
                    core::slice::from_raw_parts(f.y, sy * h),
                    core::slice::from_raw_parts(f.u, suv * (h / 2)),
                    core::slice::from_raw_parts(f.v, suv * (h / 2)),
                )
            };
            super::i420_to_nv12(
                &I420Src {
                    y: src_y,
                    y_stride: sy,
                    u: src_u,
                    v: src_v,
                    uv_stride: suv,
                    width: w,
                    height: h,
                },
                &mut Nv12Dst { y: &mut y_buf, y_stride: w, uv: &mut uv_buf, uv_stride: w },
            );
            // OpenH264 already outputs cropped display dimensions starting at (0, 0).
            let crop = RectCrop { left: 0, top: 0, right: f.width as u32, bottom: f.height as u32 };
            DecodeOutcome {
                frame: Some(DecodedFrame {
                    slot_idx: f.slot_tag as usize,
                    width: f.width,
                    height: f.height,
                    crop,
                    pic_type: 0,
                    y: y_buf,
                    uv: uv_buf,
                }),
                err_mbs: i32::from(has_err),
                failed: false,
            }
        }
    }

    impl Drop for H264Decoder {
        fn drop(&mut self) {
            if !self.ctx.is_null() {
                // SAFETY: `ctx` was created by `openh264_shim_create`.
                unsafe { openh264_shim_destroy(self.ctx) };
            }
        }
    }
}

#[cfg(not(feature = "openh264"))]
mod imp {
    use alloc::collections::VecDeque;
    use alloc::vec;

    use super::{DecodeOutcome, DecodedFrame, StreamInfo};

    /// Deterministic test decoder used when `feature = "openh264"` is disabled (default builds,
    /// `make check`, CI). Simulates genuine out-of-order B-frame display reordering (using the AU's
    /// display order tag when present) and mixes the first and last byte of each AU into the luma
    /// plane so ring-wrap and display-order tests verify real byte transport and reordering.
    pub struct H264Decoder {
        info: StreamInfo,
        reorder_delay: usize,
        seq: u32,
        /// `(display_order, frame)` pairs sorted by `display_order` on pop.
        queue: VecDeque<(u32, DecodedFrame)>,
    }

    impl H264Decoder {
        pub fn new(info: StreamInfo) -> Option<Self> {
            Some(Self {
                info,
                reorder_delay: info.frame_buf_delay.max(0) as usize,
                seq: 0,
                queue: VecDeque::new(),
            })
        }

        pub fn decode_au(&mut self, au: &[u8], slot_idx: usize) -> DecodeOutcome {
            if au.is_empty() {
                return DecodeOutcome { frame: None, err_mbs: 0, failed: false };
            }
            // Header-only Annex-B units (SPS/PPS/SEI without a VCL slice) do not produce a picture.
            if super::is_header_only_au(au) {
                return DecodeOutcome { frame: None, err_mbs: 0, failed: false };
            }
            self.seq = self.seq.wrapping_add(1);
            let w = self.info.coded_width as usize;
            let h = self.info.coded_height as usize;
            // Convention for unit tests: if an AU starts with `[0, 0, 0, 1, 0x41, b'D', key]`,
            // `key` is an explicit display-order key so tests can verify non-FIFO B-frame
            // reordering and slot preservation. Otherwise mix first & last bytes so ring-wrap
            // tests verify the actual wrapped bytes arrived intact.
            let (disp_key, y_val) =
                if au.len() == 7 && au[0..5] == [0, 0, 0, 1, 0x41] && au[5] == b'D' {
                    (u32::from(au[6]), au[6])
                } else {
                    let tag = au[0].wrapping_add(au[au.len() - 1]).wrapping_add(self.seq as u8);
                    (self.seq, tag)
                };
            let frame = DecodedFrame {
                slot_idx,
                width: self.info.coded_width,
                height: self.info.coded_height,
                crop: self.info.crop,
                pic_type: if self.seq == 1 { 0 } else { 1 },
                y: vec![y_val; w * h],
                uv: vec![128u8; w * (h / 2)],
            };
            self.queue.push_back((disp_key, frame));
            let out = if self.queue.len() > self.reorder_delay {
                self.pop_lowest_display_order()
            } else {
                None
            };
            DecodeOutcome { frame: out, err_mbs: 0, failed: false }
        }

        pub fn flush_one(&mut self) -> DecodeOutcome {
            DecodeOutcome { frame: self.pop_lowest_display_order(), err_mbs: 0, failed: false }
        }

        pub fn reset(&mut self) {
            self.queue.clear();
        }

        fn pop_lowest_display_order(&mut self) -> Option<DecodedFrame> {
            let min_pos =
                self.queue.iter().enumerate().min_by_key(|(_, (key, _))| *key).map(|(i, _)| i)?;
            self.queue.remove(min_pos).map(|(_, f)| f)
        }
    }
}

pub use imp::H264Decoder;
