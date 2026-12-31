//! i.MX6 `libvpu.so.4` C ABI types, constants, and layout assertions.
//!
//! Struct sizes, field offsets, and return codes match the head unit's `libvpu.so.4`.

use core::ffi::{c_int, c_uint, c_void};
use core::mem::{offset_of, size_of};

pub type RetCode = c_int;
pub type DecHandle = *mut c_void;

// Return codes (negative on error).
pub const RETCODE_SUCCESS: RetCode = 0;
pub const RETCODE_FAILURE: RetCode = -1;
pub const RETCODE_INVALID_PARAM: RetCode = -3;
pub const RETCODE_FRAME_NOT_COMPLETE: RetCode = -6;
pub const RETCODE_INVALID_FRAME_BUFFER: RetCode = -7;
pub const RETCODE_INSUFFICIENT_FRAME_BUFFERS: RetCode = -8;
pub const RETCODE_INVALID_STRIDE: RetCode = -9;
pub const RETCODE_WRONG_CALL_SEQUENCE: RetCode = -10;
pub const RETCODE_CALLED_BEFORE: RetCode = -12;
pub const RETCODE_NOT_INITIALIZED: RetCode = -13;
pub const RETCODE_INVALID_PIC_SIZE: RetCode = -15;
pub const RETCODE_FAILURE_TIMEOUT: RetCode = -17;

/// H.264 / AVC codec selector (`STD_AVC`).
pub const STD_AVC: c_int = 2;
/// Frame-by-frame bitstream mode (`BS_MODE_PIC_END`).
pub const BS_MODE_PIC_END: c_int = 1;
/// Minimum required size for H.264 PS and slice save buffers (`0x17e800` = 1,566,720 bytes).
pub const MIN_SAVE_BUF_SIZE: c_int = 0x0017_e800;
/// Maximum bitstream ring buffer size accepted by the hardware (24-bit limit, 1 KiB aligned).
pub const MAX_BITSTREAM_BUF_SIZE: c_int = 0x00ff_fc00;
/// Bitstream ring buffer slack subtracted by `vpu_DecGetBitstreamBuffer`.
pub const BITSTREAM_SPACE_RESERVE: usize = 2049;
/// Minimum coded picture dimension accepted by `vpu_DecGetInitialInfo`.
pub const MIN_PIC_DIM: c_int = 64;

/// `vpu_versioninfo` (`sizeof = 12`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct VpuVersionInfo {
    pub fw_version: c_uint,
    pub api_version: c_uint,
    pub lib_version: c_uint,
}

/// `vpu_mem_desc` (`sizeof = 0x10` / 16 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct VpuMemDesc {
    pub size: c_int,
    pub phy_addr: u32,
    pub cpu_addr: u32,
    pub virt_uaddr: u32,
}

/// `DecOpenParam` (`sizeof = 0x58` / 88 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DecOpenParam {
    pub bitstream_format: c_int,
    pub bitstream_buffer: u32,
    pub _pad_08: u32,
    pub bitstream_buffer_size: c_int,
    pub qp_report: c_int,
    pub mp4_deblk_enable: c_int,
    pub reorder_enable: c_int,
    pub chroma_interleave: c_int,
    pub file_play_enable: c_int,
    pub pic_width: c_int,
    pub pic_height: c_int,
    pub avc_extension: c_int,
    pub dynamic_alloc_enable: c_int,
    pub stream_start_byte_offset: c_int,
    pub mjpg_thumbnail_dec_enable: c_int,
    pub ps_save_buffer: u32,
    pub ps_save_buffer_size: c_int,
    pub mp4_class: c_int,
    pub map_type: c_int,
    pub tiled2_linear_enable: c_int,
    pub bitstream_mode: c_int,
    pub jpg_line_buffer_mode: c_int,
}

/// Crop rectangle `[left, top, right, bottom]` used in `DecInitialInfo` and `DecOutputInfo`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RectCrop {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

/// `DecInitialInfo` (`sizeof = 0xd0` / 208 B).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DecInitialInfo {
    pub pic_width: c_int,
    pub pic_height: c_int,
    pub _pad_08: u32,
    pub frame_rate_res: u32,
    pub frame_rate_div: u32,
    pub pic_crop_rect: RectCrop,
    pub _pad_24: [u32; 4],
    pub min_frame_buffer_count: c_int,
    pub frame_buf_delay: c_int,
    pub _pad_3c: [u32; 5],
    pub _always_one_50: c_int,
    pub _pad_54: [u32; 2],
    pub interlace: c_int,
    pub _pad_60: [u32; 7],
    pub errorcode: c_int,
    pub _tail_80: [u32; 20],
}

impl Default for DecInitialInfo {
    fn default() -> Self {
        // SAFETY: all-zero is a valid `DecInitialInfo`.
        unsafe { core::mem::zeroed() }
    }
}

/// `FrameBuffer` (`sizeof = 0x1c` / 28 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameBuffer {
    pub stride_y: c_int,
    pub stride_c: c_int,
    pub my_index: c_int,
    pub buf_y: u32,
    pub buf_cb: u32,
    pub buf_cr: u32,
    pub buf_mv_col: u32,
}

/// `DecBufInfo` (`sizeof = 0x1c` / 28 B, writable by `vpu_DecRegisterFrameBuffer`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DecBufInfo {
    pub slice_save_buffer: u32,
    pub slice_save_buffer_size: c_int,
    pub vp8_mb_data_buf: u32,
    pub vp8_mb_data_buf_size: c_int,
    pub max_dec_mb_x: c_int,
    pub max_dec_mb_y: c_int,
    pub max_dec_mb_num: c_int,
}

/// `DecParam` (`sizeof = 0x34` / 52 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DecParam {
    pub words: [c_int; 13],
}

/// `DecOutputInfo` (`sizeof = 0x16c` / 364 B).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DecOutputInfo {
    pub index_frame_display: c_int,
    pub index_frame_decoded: c_int,
    pub _pad_08: c_int,
    pub pic_type: c_int,
    pub _pad_10: [c_int; 2],
    pub num_of_err_mbs: c_int,
    pub _pad_1c: [c_int; 7],
    pub decoding_success: c_int,
    pub _pad_3c: [c_int; 8],
    pub dec_pic_height: c_int,
    pub dec_pic_width: c_int,
    pub dec_pic_crop: RectCrop,
    pub _tail_74: [u32; 62],
}

impl Default for DecOutputInfo {
    fn default() -> Self {
        // SAFETY: all-zero is a valid `DecOutputInfo`.
        unsafe { core::mem::zeroed() }
    }
}

// Compile-time ABI layout assertions matching the head unit's libvpu.so.4.
const _: () = {
    assert!(size_of::<VpuMemDesc>() == 0x10);
    assert!(offset_of!(VpuMemDesc, size) == 0x00);
    assert!(offset_of!(VpuMemDesc, phy_addr) == 0x04);
    assert!(offset_of!(VpuMemDesc, cpu_addr) == 0x08);
    assert!(offset_of!(VpuMemDesc, virt_uaddr) == 0x0c);

    assert!(size_of::<DecOpenParam>() == 0x58);
    assert!(offset_of!(DecOpenParam, bitstream_format) == 0x00);
    assert!(offset_of!(DecOpenParam, bitstream_buffer) == 0x04);
    assert!(offset_of!(DecOpenParam, bitstream_buffer_size) == 0x0c);
    assert!(offset_of!(DecOpenParam, reorder_enable) == 0x18);
    assert!(offset_of!(DecOpenParam, chroma_interleave) == 0x1c);
    assert!(offset_of!(DecOpenParam, file_play_enable) == 0x20);
    assert!(offset_of!(DecOpenParam, pic_width) == 0x24);
    assert!(offset_of!(DecOpenParam, pic_height) == 0x28);
    assert!(offset_of!(DecOpenParam, ps_save_buffer) == 0x3c);
    assert!(offset_of!(DecOpenParam, ps_save_buffer_size) == 0x40);
    assert!(offset_of!(DecOpenParam, map_type) == 0x48);
    assert!(offset_of!(DecOpenParam, tiled2_linear_enable) == 0x4c);
    assert!(offset_of!(DecOpenParam, bitstream_mode) == 0x50);
    assert!(offset_of!(DecOpenParam, jpg_line_buffer_mode) == 0x54);

    assert!(size_of::<DecInitialInfo>() == 0xd0);
    assert!(offset_of!(DecInitialInfo, pic_width) == 0x00);
    assert!(offset_of!(DecInitialInfo, pic_height) == 0x04);
    assert!(offset_of!(DecInitialInfo, frame_rate_res) == 0x0c);
    assert!(offset_of!(DecInitialInfo, frame_rate_div) == 0x10);
    assert!(offset_of!(DecInitialInfo, pic_crop_rect) == 0x14);
    assert!(offset_of!(DecInitialInfo, min_frame_buffer_count) == 0x34);
    assert!(offset_of!(DecInitialInfo, frame_buf_delay) == 0x38);
    assert!(offset_of!(DecInitialInfo, interlace) == 0x5c);
    assert!(offset_of!(DecInitialInfo, errorcode) == 0x7c);

    assert!(size_of::<FrameBuffer>() == 0x1c);
    assert!(offset_of!(FrameBuffer, stride_y) == 0x00);
    assert!(offset_of!(FrameBuffer, stride_c) == 0x04);
    assert!(offset_of!(FrameBuffer, my_index) == 0x08);
    assert!(offset_of!(FrameBuffer, buf_y) == 0x0c);
    assert!(offset_of!(FrameBuffer, buf_cb) == 0x10);
    assert!(offset_of!(FrameBuffer, buf_cr) == 0x14);
    assert!(offset_of!(FrameBuffer, buf_mv_col) == 0x18);

    assert!(size_of::<DecBufInfo>() == 0x1c);
    assert!(offset_of!(DecBufInfo, slice_save_buffer) == 0x00);
    assert!(offset_of!(DecBufInfo, slice_save_buffer_size) == 0x04);
    assert!(offset_of!(DecBufInfo, max_dec_mb_x) == 0x10);
    assert!(offset_of!(DecBufInfo, max_dec_mb_y) == 0x14);
    assert!(offset_of!(DecBufInfo, max_dec_mb_num) == 0x18);

    assert!(size_of::<DecParam>() == 0x34);

    assert!(size_of::<DecOutputInfo>() == 0x16c);
    assert!(offset_of!(DecOutputInfo, index_frame_display) == 0x00);
    assert!(offset_of!(DecOutputInfo, index_frame_decoded) == 0x04);
    assert!(offset_of!(DecOutputInfo, pic_type) == 0x0c);
    assert!(offset_of!(DecOutputInfo, num_of_err_mbs) == 0x18);
    assert!(offset_of!(DecOutputInfo, decoding_success) == 0x38);
    assert!(offset_of!(DecOutputInfo, dec_pic_height) == 0x5c);
    assert!(offset_of!(DecOutputInfo, dec_pic_width) == 0x60);
    assert!(offset_of!(DecOutputInfo, dec_pic_crop) == 0x64);
};
