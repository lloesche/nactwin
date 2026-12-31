//! `libvpu.so.4`: software i.MX6 VPU decoder for **test machines only** (`make soft-vpu`).
//!
//! Implements the 22 C symbols of the head unit's `/usr/lib/libvpu.so.4` backed by a single-thread
//! scalar OpenH264 H.264 decoder (enabled via `--features openh264`, off by default and excluded
//! from release payloads and CI artifacts). See `docs/soft-vpu.md` for build and install usage.
//!
//! ## CarPlay isolation
//!
//! On `vpu_Init`, the library checks `/proc/self/maps` for `libNmeVideoVPU`. If present (or if
//! `/proc/self/maps` cannot be read), `vpu_Init` returns `RETCODE_FAILURE` (`-1`) so Cinemo keeps
//! its existing `libNmeVideoSW.so` fallback without calling `libGAL.so`.
//!
//! ## Differences from the real i.MX6 chip
//!
//! - **DMA read speed:** `mxc_vpu.ko` maps `IOGetVirtMem` buffers `pgprot_writecombine` (uncached
//!   CPU reads on Cortex-A9), whereas these buffers are ordinary cached RAM.
//! - **DPB reference tracking:** OpenH264 does not expose its internal reference list, so decoded
//!   slots stay reserved for the SPS `max_num_ref_frames` window in addition to reorder delay and
//!   `vpu_DecClrDispFlag` display locks.
//! - **Inter-process lock:** except under `NAC_VPU_FAULT=busy`, the lock between processes is not
//!   emulated.
//! - **One instance per process:** only one open decoder handle per process is supported.
//! - **`frameBufDelay` and `minFrameBufferCount` are estimates:** derived from SPS profile and
//!   `max_num_ref_frames`.
//! - **`reorderEnable = 0`:** not emulated; display reordering is always active.
//! - **Sizes over `120 × 68` macroblocks:** not supported.
//! - **Interlaced streams:** not supported.
//! - **Error-MB fault injection:** not implemented (real OpenH264 decode errors are propagated
//!   with concealment disabled).
//!
//! ## Enforced ABI & Safety Rules (always logged; strict abort on by default, `NAC_VPU_STRICT=0` disables)
//!
//! | Rule | Check | RetCode | Breaking host test |
//! | --- | --- | ---: | --- |
//! | `R01` | `vpu_Init` required before any `vpu_*` call | `-13` | `rule_r01_not_initialized` |
//! | `R02` | `DecOpenParam` format/align/size (`<= 0xfffc00`)/mode/`psSaveBuffer`/overlap | `-3` | `rule_r02_invalid_open_param` |
//! | `R03` | `vpu_DecGetInitialInfo` requires `SetEscSeqInit(1)` | `-10` | `rule_r03_missing_esc_seq_init` |
//! | `R04` | `vpu_DecGetInitialInfo` called twice | `-12` | `rule_r04_initial_info_called_before` |
//! | `R05` | Coded picture `< 64 px` | `-15` | `rule_r05_invalid_pic_size` |
//! | `R06` | `stride < width`, `stride % 8 != 0`, or `strideY`/`strideC` mismatch | `-9` | `rule_r06_invalid_stride` |
//! | `R07` | Fewer framebuffers than `minFrameBufferCount` (warns if `< min + 6`) | `-8` | `rule_r07_insufficient_frame_buffers` |
//! | `R08` | Invalid or overlapping `sliceSaveBuffer` or `bufY`/`bufCb`/`bufMvCol` | `-7` | `rule_r08_invalid_frame_buffer` |
//! | `R09` | `vpu_DecClrDispFlag` while decode in flight | `-10` | `rule_r09_clr_disp_while_busy` |
//! | `R10` | `vpu_DecClrDispFlag` out-of-range index | `-3` | `rule_r10_clr_disp_invalid_index` |
//! | `R11` | `GetOutputInfo` before wait / without start / after reset; `SWReset` without `Update(0)`; flush in flight | `-10` | `rule_r11_get_output_wrong_sequence` |
//! | `R12` | `vpu_DecClose` while decode in flight | `-6` | `rule_r12_close_while_busy` |
//! | `R13` | `IOFreeVirtMem`/`IOFreePhyMem` while handle is open | `-10` | `rule_r13_free_while_open` |
//! | `R14` | `vpu_UnInit` with open handle or leaked buffers | `-1` | `rule_r14_leaked_at_uninit` |
//! | `R15` | Null pointer or invalid handle/size | `-3` | `rule_r15_invalid_param` |
//!
//! ## Fault Injection (`NAC_VPU_FAULT`)
//!
//! - `NAC_VPU_FAULT=busy`: holds the VPU lock briefly during `vpu_DecStartOneFrame` so a picture
//!   waits.
//! - `NAC_VPU_FAULT=hang`: `vpu_IsBusy()` stays `1` and `vpu_WaitForInt()` times out until
//!   `vpu_SWReset()` is called.

#![cfg_attr(all(target_arch = "arm", target_os = "linux"), no_std)]

extern crate alloc;

pub mod abi;
pub mod api;
pub mod checks;
pub mod decoder;
pub mod engine;
pub mod memory;

#[cfg(all(target_arch = "arm", target_os = "linux"))]
use guest_runtime as _;

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use crate::abi::*;
    use crate::checks::{FaultMode, Policy, Rule, maps_contains_cinemo_vpu};
    use crate::decoder::{I420Src, Nv12Dst, i420_to_nv12, parse_sps};
    use crate::engine::VpuEngine;

    /// Builds a valid H.264 Annex-B SPS NAL unit for `(coded_w, coded_h)` with optional right/bottom
    /// crop and `max_num_ref_frames` (High profile 100 when `refs >= 2`, Baseline 66 otherwise).
    fn make_sps(coded_w: u32, coded_h: u32, crop_r: u32, crop_b: u32, refs: u32) -> Vec<u8> {
        struct BitWriter {
            bytes: Vec<u8>,
            cur: u8,
            bits: u8,
        }
        impl BitWriter {
            fn new() -> Self {
                Self { bytes: Vec::new(), cur: 0, bits: 0 }
            }
            fn bit(&mut self, b: u32) {
                self.cur = (self.cur << 1) | ((b & 1) as u8);
                self.bits += 1;
                if self.bits == 8 {
                    self.bytes.push(self.cur);
                    self.cur = 0;
                    self.bits = 0;
                }
            }
            fn bits_n(&mut self, v: u32, n: usize) {
                for i in (0..n).rev() {
                    self.bit((v >> i) & 1);
                }
            }
            fn ue(&mut self, v: u32) {
                let code = v + 1;
                let len = 32 - code.leading_zeros() as usize;
                for _ in 0..(len - 1) {
                    self.bit(0);
                }
                self.bits_n(code, len);
            }
            fn finish(mut self) -> Vec<u8> {
                self.bit(1);
                if self.bits > 0 {
                    self.cur <<= 8 - self.bits;
                    self.bytes.push(self.cur);
                }
                self.bytes
            }
        }

        let mut bw = BitWriter::new();
        let profile = if refs >= 2 { 100 } else { 66 };
        bw.bits_n(profile, 8);
        bw.bits_n(0, 8);
        bw.bits_n(31, 8);
        bw.ue(0);
        if profile == 100 {
            bw.ue(1);
            bw.ue(0);
            bw.ue(0);
            bw.bit(0);
            bw.bit(0);
        }
        bw.ue(0);
        bw.ue(0);
        bw.ue(0);
        bw.ue(refs);
        bw.bit(0);
        bw.ue(coded_w / 16 - 1);
        bw.ue(coded_h / 16 - 1);
        bw.bit(1);
        bw.bit(1);
        if crop_r > 0 || crop_b > 0 {
            bw.bit(1);
            bw.ue(0);
            bw.ue(crop_r / 2);
            bw.ue(0);
            bw.ue(crop_b / 2);
        } else {
            bw.bit(0);
        }
        bw.bit(0);

        let rbsp = bw.finish();
        let mut nal = vec![0, 0, 0, 1, 0x67];
        let mut zeros = 0u8;
        for b in rbsp {
            if zeros >= 2 && b <= 3 {
                nal.push(3);
                zeros = 0;
            }
            nal.push(b);
            zeros = if b == 0 { zeros.saturating_add(1) } else { 0 };
        }
        nal
    }

    struct Fixture {
        engine: VpuEngine,
        handle: usize,
        bs: VpuMemDesc,
        ps: VpuMemDesc,
        slice: VpuMemDesc,
        fb_mems: Vec<(VpuMemDesc, VpuMemDesc)>,
        fbs: Vec<FrameBuffer>,
    }

    impl Fixture {
        fn open_with(coded_w: u32, coded_h: u32, crop_r: u32, crop_b: u32, refs: u32) -> Self {
            let mut engine = VpuEngine::new(Policy::default());
            assert_eq!(engine.init(false), RETCODE_SUCCESS);

            let mut bs = VpuMemDesc { size: 512 * 1024, ..Default::default() };
            assert_eq!(engine.io_get_phy_mem(&mut bs), RETCODE_SUCCESS);
            assert!(engine.io_get_virt_mem(&mut bs) != 0);

            let mut ps = VpuMemDesc { size: MIN_SAVE_BUF_SIZE, ..Default::default() };
            assert_eq!(engine.io_get_phy_mem(&mut ps), RETCODE_SUCCESS);

            let mut slice = VpuMemDesc { size: MIN_SAVE_BUF_SIZE, ..Default::default() };
            assert_eq!(engine.io_get_phy_mem(&mut slice), RETCODE_SUCCESS);

            let open_param = DecOpenParam {
                bitstream_format: STD_AVC,
                bitstream_buffer: bs.phy_addr,
                bitstream_buffer_size: bs.size,
                reorder_enable: 1,
                chroma_interleave: 1,
                pic_width: coded_w as i32,
                pic_height: coded_h as i32,
                ps_save_buffer: ps.phy_addr,
                ps_save_buffer_size: ps.size,
                bitstream_mode: BS_MODE_PIC_END,
                ..Default::default()
            };
            let handle = engine.dec_open(&open_param).expect("dec_open");

            let sps = make_sps(coded_w, coded_h, crop_r, crop_b, refs);
            let (_, wr, _) = engine.dec_get_bitstream_buffer(handle).unwrap();
            let dst = engine.mem.resolve_mut(wr, sps.len()).unwrap();
            // SAFETY: `dst` points to allocated ring space for `sps.len()` bytes.
            unsafe { core::ptr::copy_nonoverlapping(sps.as_ptr(), dst, sps.len()) };
            assert_eq!(
                engine.dec_update_bitstream_buffer(handle, sps.len() as i32),
                RETCODE_SUCCESS
            );

            Self { engine, handle, bs, ps, slice, fb_mems: Vec::new(), fbs: Vec::new() }
        }

        fn alloc_framebuffers(&mut self, info: &DecInitialInfo, extra_bufs: usize) {
            let num = info.min_frame_buffer_count as usize + extra_bufs;
            let stride = info.pic_width;
            let y_size = (stride * info.pic_height) as usize;
            let yuv_size = y_size * 3 / 2;
            let mv_size = y_size / 4;

            for i in 0..num {
                let mut yuv = VpuMemDesc { size: yuv_size as i32, ..Default::default() };
                assert_eq!(self.engine.io_get_phy_mem(&mut yuv), RETCODE_SUCCESS);
                assert!(self.engine.io_get_virt_mem(&mut yuv) != 0);
                let mut mv = VpuMemDesc { size: mv_size as i32, ..Default::default() };
                assert_eq!(self.engine.io_get_phy_mem(&mut mv), RETCODE_SUCCESS);
                self.fbs.push(FrameBuffer {
                    stride_y: stride,
                    stride_c: stride,
                    my_index: i as i32,
                    buf_y: yuv.phy_addr,
                    buf_cb: yuv.phy_addr + y_size as u32,
                    buf_cr: 0,
                    buf_mv_col: mv.phy_addr,
                });
                self.fb_mems.push((yuv, mv));
            }
        }

        fn init_and_register(&mut self, extra_bufs: usize) -> DecInitialInfo {
            assert_eq!(self.engine.dec_set_esc_seq_init(self.handle, 1), RETCODE_SUCCESS);
            let mut info = DecInitialInfo::default();
            assert_eq!(self.engine.dec_get_initial_info(self.handle, &mut info), RETCODE_SUCCESS);
            assert_eq!(self.engine.dec_set_esc_seq_init(self.handle, 0), RETCODE_SUCCESS);
            self.alloc_framebuffers(&info, extra_bufs);

            let mut buf_info = DecBufInfo {
                slice_save_buffer: self.slice.phy_addr,
                slice_save_buffer_size: self.slice.size,
                ..Default::default()
            };
            assert_eq!(
                self.engine.dec_register_frame_buffer(
                    self.handle,
                    &self.fbs,
                    info.pic_width,
                    &mut buf_info
                ),
                RETCODE_SUCCESS
            );
            assert_eq!(buf_info.max_dec_mb_x, 120);
            assert_eq!(buf_info.max_dec_mb_y, 68);
            assert_eq!(buf_info.max_dec_mb_num, 120 * 68);
            for i in 0..self.fbs.len() {
                assert_eq!(self.engine.dec_clr_disp_flag(self.handle, i as i32), RETCODE_SUCCESS);
            }
            info
        }

        fn feed_au(&mut self, bytes: &[u8]) {
            let (_, wr, _) = self.engine.dec_get_bitstream_buffer(self.handle).unwrap();
            let bs_end = self.bs.phy_addr + self.bs.size as u32;
            let first = bytes.len().min((bs_end - wr) as usize);
            let p1 = self.engine.mem.resolve_mut(wr, first).unwrap();
            // SAFETY: valid ring slice.
            unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), p1, first) };
            if first < bytes.len() {
                let p2 =
                    self.engine.mem.resolve_mut(self.bs.phy_addr, bytes.len() - first).unwrap();
                // SAFETY: valid wrapped ring slice.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        bytes.as_ptr().add(first),
                        p2,
                        bytes.len() - first,
                    )
                };
            }
            assert_eq!(
                self.engine.dec_update_bitstream_buffer(self.handle, bytes.len() as i32),
                RETCODE_SUCCESS
            );
        }

        fn slot_luma0(&self, idx: i32) -> u8 {
            let phy = self.fbs[idx as usize].buf_y;
            self.engine.mem.resolve_slice(phy, 1).unwrap()[0]
        }

        fn wait_done(&mut self) {
            while self.engine.is_busy() != 0 {
                assert!(!self.engine.wait_for_int_step());
            }
        }

        fn start_and_get(&mut self) -> DecOutputInfo {
            assert_eq!(self.engine.dec_start_one_frame(self.handle), RETCODE_SUCCESS);
            self.wait_done();
            let mut out = DecOutputInfo::default();
            assert_eq!(self.engine.dec_get_output_info(self.handle, &mut out), RETCODE_SUCCESS);
            out
        }

        fn close_and_free(mut self) {
            assert_eq!(self.engine.dec_close(self.handle), RETCODE_SUCCESS);
            for (mut yuv, mut mv) in self.fb_mems.drain(..) {
                assert_eq!(self.engine.io_free_virt_mem(&mut yuv), RETCODE_SUCCESS);
                assert_eq!(self.engine.io_free_phy_mem(&mut yuv), RETCODE_SUCCESS);
                assert_eq!(self.engine.io_free_phy_mem(&mut mv), RETCODE_SUCCESS);
            }
            assert_eq!(self.engine.io_free_virt_mem(&mut self.bs), RETCODE_SUCCESS);
            assert_eq!(self.engine.io_free_phy_mem(&mut self.bs), RETCODE_SUCCESS);
            assert_eq!(self.engine.io_free_phy_mem(&mut self.ps), RETCODE_SUCCESS);
            assert_eq!(self.engine.io_free_phy_mem(&mut self.slice), RETCODE_SUCCESS);
            assert_eq!(self.engine.uninit(), RETCODE_SUCCESS);
        }
    }

    #[test]
    fn rule_r01_not_initialized() {
        let mut e = VpuEngine::new(Policy::default());
        let mut ver = VpuVersionInfo::default();
        assert_eq!(e.get_version_info(&mut ver), RETCODE_NOT_INITIALIZED);
        assert_eq!(e.dec_open(&DecOpenParam::default()), Err(RETCODE_NOT_INITIALIZED));
    }

    #[test]
    fn rule_r02_invalid_open_param() {
        let mut e = VpuEngine::new(Policy::default());
        assert_eq!(e.init(false), RETCODE_SUCCESS);

        let mut bs = VpuMemDesc { size: 65536, ..Default::default() };
        assert_eq!(e.io_get_phy_mem(&mut bs), RETCODE_SUCCESS);
        let mut ps = VpuMemDesc { size: MIN_SAVE_BUF_SIZE, ..Default::default() };
        assert_eq!(e.io_get_phy_mem(&mut ps), RETCODE_SUCCESS);
        let mut huge_bs = VpuMemDesc { size: MAX_BITSTREAM_BUF_SIZE + 1024, ..Default::default() };
        assert_eq!(e.io_get_phy_mem(&mut huge_bs), RETCODE_SUCCESS);

        let valid = DecOpenParam {
            bitstream_format: STD_AVC,
            bitstream_buffer: bs.phy_addr,
            bitstream_buffer_size: bs.size,
            chroma_interleave: 1,
            ps_save_buffer: ps.phy_addr,
            ps_save_buffer_size: ps.size,
            bitstream_mode: BS_MODE_PIC_END,
            ..Default::default()
        };

        // Test each field independently with all other fields valid.
        assert_eq!(
            e.dec_open(&DecOpenParam { bitstream_format: 0, ..valid }),
            Err(RETCODE_INVALID_PARAM)
        );
        assert_eq!(
            e.dec_open(&DecOpenParam { bitstream_buffer: bs.phy_addr + 4, ..valid }),
            Err(RETCODE_INVALID_PARAM)
        );
        assert_eq!(
            e.dec_open(&DecOpenParam {
                bitstream_buffer: huge_bs.phy_addr,
                bitstream_buffer_size: huge_bs.size,
                ..valid
            }),
            Err(RETCODE_INVALID_PARAM)
        );
        assert_eq!(
            e.dec_open(&DecOpenParam { file_play_enable: 1, ..valid }),
            Err(RETCODE_INVALID_PARAM)
        );
        assert_eq!(
            e.dec_open(&DecOpenParam { chroma_interleave: 0, ..valid }),
            Err(RETCODE_INVALID_PARAM)
        );
        assert_eq!(e.dec_open(&DecOpenParam { map_type: 1, ..valid }), Err(RETCODE_INVALID_PARAM));
        assert_eq!(
            e.dec_open(&DecOpenParam { bitstream_mode: 0, ..valid }),
            Err(RETCODE_INVALID_PARAM)
        );
        assert_eq!(
            e.dec_open(&DecOpenParam { ps_save_buffer: 0, ps_save_buffer_size: 0, ..valid }),
            Err(RETCODE_INVALID_PARAM)
        );
        // Overlapping bitstreamBuffer and psSaveBuffer rejected.
        assert_eq!(
            e.dec_open(&DecOpenParam {
                bitstream_buffer: ps.phy_addr,
                bitstream_buffer_size: 65536,
                ..valid
            }),
            Err(RETCODE_INVALID_PARAM)
        );
        assert_eq!(e.last_rule, Some(Rule::InvalidOpenParam));
    }

    #[test]
    fn rule_r03_missing_esc_seq_init() {
        let mut fx = Fixture::open_with(800, 432, 0, 8, 2);
        let mut info = DecInitialInfo::default();
        assert_eq!(
            fx.engine.dec_get_initial_info(fx.handle, &mut info),
            RETCODE_WRONG_CALL_SEQUENCE
        );
        assert_eq!(fx.engine.last_rule, Some(Rule::MissingEscSeqInit));
        fx.close_and_free();
    }

    #[test]
    fn rule_r04_initial_info_called_before() {
        let mut fx = Fixture::open_with(800, 432, 0, 8, 2);
        let mut info = DecInitialInfo::default();
        assert_eq!(fx.engine.dec_set_esc_seq_init(fx.handle, 1), RETCODE_SUCCESS);
        assert_eq!(fx.engine.dec_get_initial_info(fx.handle, &mut info), RETCODE_SUCCESS);
        assert_eq!(fx.engine.dec_get_initial_info(fx.handle, &mut info), RETCODE_CALLED_BEFORE);
        fx.close_and_free();
    }

    #[test]
    fn rule_r05_invalid_pic_size() {
        let mut fx = Fixture::open_with(48, 48, 0, 0, 1);
        let mut info = DecInitialInfo::default();
        assert_eq!(fx.engine.dec_set_esc_seq_init(fx.handle, 1), RETCODE_SUCCESS);
        assert_eq!(fx.engine.dec_get_initial_info(fx.handle, &mut info), RETCODE_INVALID_PIC_SIZE);
        fx.close_and_free();
    }

    #[test]
    fn rule_r06_invalid_stride() {
        let mut fx = Fixture::open_with(800, 432, 0, 8, 2);
        let mut info = DecInitialInfo::default();
        assert_eq!(fx.engine.dec_set_esc_seq_init(fx.handle, 1), RETCODE_SUCCESS);
        assert_eq!(fx.engine.dec_get_initial_info(fx.handle, &mut info), RETCODE_SUCCESS);
        fx.alloc_framebuffers(&info, 0);
        let mut bi = DecBufInfo {
            slice_save_buffer: fx.slice.phy_addr,
            slice_save_buffer_size: fx.slice.size,
            ..Default::default()
        };
        assert_eq!(
            fx.engine.dec_register_frame_buffer(fx.handle, &fx.fbs, 804, &mut bi),
            RETCODE_INVALID_STRIDE
        );
        assert_eq!(
            fx.engine.dec_register_frame_buffer(fx.handle, &fx.fbs, 792, &mut bi),
            RETCODE_INVALID_STRIDE
        );
        // Mismatched FrameBuffer.stride_y / stride_c rejected even when stride arg is valid.
        let mut bad_y = fx.fbs.clone();
        bad_y[0].stride_y = 816;
        assert_eq!(
            fx.engine.dec_register_frame_buffer(fx.handle, &bad_y, 800, &mut bi),
            RETCODE_INVALID_STRIDE
        );
        let mut bad_c = fx.fbs.clone();
        bad_c[0].stride_c = 816;
        assert_eq!(
            fx.engine.dec_register_frame_buffer(fx.handle, &bad_c, 800, &mut bi),
            RETCODE_INVALID_STRIDE
        );
        fx.close_and_free();
    }

    #[test]
    fn rule_r07_insufficient_frame_buffers() {
        let mut fx = Fixture::open_with(800, 432, 0, 8, 2);
        let mut info = DecInitialInfo::default();
        assert_eq!(fx.engine.dec_set_esc_seq_init(fx.handle, 1), RETCODE_SUCCESS);
        assert_eq!(fx.engine.dec_get_initial_info(fx.handle, &mut info), RETCODE_SUCCESS);
        let fbs = vec![FrameBuffer::default(); (info.min_frame_buffer_count - 1) as usize];
        let mut bi = DecBufInfo {
            slice_save_buffer: fx.slice.phy_addr,
            slice_save_buffer_size: fx.slice.size,
            ..Default::default()
        };
        assert_eq!(
            fx.engine.dec_register_frame_buffer(fx.handle, &fbs, 800, &mut bi),
            RETCODE_INSUFFICIENT_FRAME_BUFFERS
        );
        fx.close_and_free();
    }

    #[test]
    fn rule_r08_invalid_frame_buffer() {
        let mut fx = Fixture::open_with(800, 432, 0, 8, 2);
        let mut info = DecInitialInfo::default();
        assert_eq!(fx.engine.dec_set_esc_seq_init(fx.handle, 1), RETCODE_SUCCESS);
        assert_eq!(fx.engine.dec_get_initial_info(fx.handle, &mut info), RETCODE_SUCCESS);
        fx.alloc_framebuffers(&info, 0);

        let valid_bi = DecBufInfo {
            slice_save_buffer: fx.slice.phy_addr,
            slice_save_buffer_size: fx.slice.size,
            ..Default::default()
        };

        // Missing sliceSaveBuffer alone.
        let mut bi = DecBufInfo::default();
        assert_eq!(
            fx.engine.dec_register_frame_buffer(fx.handle, &fx.fbs, 800, &mut bi),
            RETCODE_INVALID_FRAME_BUFFER
        );
        // Zero bufMvCol alone (bufY, bufCb, sliceSaveBuffer all valid).
        let mut bad_mv = fx.fbs.clone();
        bad_mv[0].buf_mv_col = 0;
        bi = valid_bi;
        assert_eq!(
            fx.engine.dec_register_frame_buffer(fx.handle, &bad_mv, 800, &mut bi),
            RETCODE_INVALID_FRAME_BUFFER
        );
        // Zero bufY alone.
        let mut bad_y = fx.fbs.clone();
        bad_y[0].buf_y = 0;
        bi = valid_bi;
        assert_eq!(
            fx.engine.dec_register_frame_buffer(fx.handle, &bad_y, 800, &mut bi),
            RETCODE_INVALID_FRAME_BUFFER
        );
        // Overlapping bufY and bufCb rejected.
        let mut overlap = fx.fbs.clone();
        overlap[0].buf_cb = overlap[0].buf_y + 1024;
        bi = valid_bi;
        assert_eq!(
            fx.engine.dec_register_frame_buffer(fx.handle, &overlap, 800, &mut bi),
            RETCODE_INVALID_FRAME_BUFFER
        );
        // Two framebuffers sharing the same bufY rejected.
        let mut dup = fx.fbs.clone();
        dup[1].buf_y = dup[0].buf_y;
        bi = valid_bi;
        assert_eq!(
            fx.engine.dec_register_frame_buffer(fx.handle, &dup, 800, &mut bi),
            RETCODE_INVALID_FRAME_BUFFER
        );
        fx.close_and_free();
    }

    #[test]
    fn rule_r09_clr_disp_while_busy() {
        let mut fx = Fixture::open_with(800, 432, 0, 8, 1);
        fx.init_and_register(2);
        fx.feed_au(&[0, 0, 0, 1, 0x65, 0x88]);
        assert_eq!(fx.engine.dec_start_one_frame(fx.handle), RETCODE_SUCCESS);
        assert_eq!(fx.engine.dec_clr_disp_flag(fx.handle, 0), RETCODE_WRONG_CALL_SEQUENCE);
        fx.wait_done();
        let mut out = DecOutputInfo::default();
        assert_eq!(fx.engine.dec_get_output_info(fx.handle, &mut out), RETCODE_SUCCESS);
        fx.close_and_free();
    }

    #[test]
    fn rule_r10_clr_disp_invalid_index() {
        let mut fx = Fixture::open_with(800, 432, 0, 8, 1);
        fx.init_and_register(0);
        assert_eq!(fx.engine.dec_clr_disp_flag(fx.handle, -1), RETCODE_INVALID_PARAM);
        assert_eq!(fx.engine.dec_clr_disp_flag(fx.handle, 99), RETCODE_INVALID_PARAM);
        fx.close_and_free();
    }

    #[test]
    fn rule_r11_get_output_wrong_sequence() {
        let mut fx = Fixture::open_with(800, 432, 0, 8, 1);
        fx.init_and_register(0);
        let mut out = DecOutputInfo::default();
        // Without StartOneFrame.
        assert_eq!(fx.engine.dec_get_output_info(fx.handle, &mut out), RETCODE_WRONG_CALL_SEQUENCE);
        // After StartOneFrame without waiting (must be busy until WaitForInt or IsBusy == 0).
        fx.feed_au(&[0, 0, 0, 1, 0x65, 0x88]);
        assert_eq!(fx.engine.dec_start_one_frame(fx.handle), RETCODE_SUCCESS);
        assert_eq!(fx.engine.dec_get_output_info(fx.handle, &mut out), RETCODE_WRONG_CALL_SEQUENCE);
        // Ignoring IsBusy() == 1 and calling GetOutputInfo must also fail!
        assert_eq!(fx.engine.is_busy(), 1);
        assert_eq!(fx.engine.dec_get_output_info(fx.handle, &mut out), RETCODE_WRONG_CALL_SEQUENCE);
        // BitBufferFlush while in flight is rejected.
        assert_eq!(fx.engine.dec_bit_buffer_flush(fx.handle), RETCODE_WRONG_CALL_SEQUENCE);
        // SWReset without Update(0) is rejected when not hung.
        assert_eq!(fx.engine.sw_reset(fx.handle), RETCODE_WRONG_CALL_SEQUENCE);
        // Update(0) then SWReset succeeds, and GetOutputInfo afterwards is rejected.
        assert_eq!(fx.engine.dec_update_bitstream_buffer(fx.handle, 0), RETCODE_SUCCESS);
        assert_eq!(fx.engine.sw_reset(fx.handle), RETCODE_SUCCESS);
        assert_eq!(fx.engine.dec_get_output_info(fx.handle, &mut out), RETCODE_WRONG_CALL_SEQUENCE);
        fx.close_and_free();
    }

    #[test]
    fn rule_r12_close_while_busy() {
        let mut fx = Fixture::open_with(800, 432, 0, 8, 1);
        fx.init_and_register(0);
        fx.feed_au(&[0, 0, 0, 1, 0x65, 0x88]);
        assert_eq!(fx.engine.dec_start_one_frame(fx.handle), RETCODE_SUCCESS);
        assert_eq!(fx.engine.dec_close(fx.handle), RETCODE_FRAME_NOT_COMPLETE);
        assert_eq!(fx.engine.dec_update_bitstream_buffer(fx.handle, 0), RETCODE_SUCCESS);
        assert_eq!(fx.engine.sw_reset(fx.handle), RETCODE_SUCCESS);
        fx.close_and_free();
    }

    #[test]
    fn rule_r13_free_while_open() {
        let mut fx = Fixture::open_with(800, 432, 0, 8, 1);
        assert_eq!(fx.engine.io_free_virt_mem(&mut fx.bs), RETCODE_WRONG_CALL_SEQUENCE);
        assert_eq!(fx.engine.io_free_phy_mem(&mut fx.ps), RETCODE_WRONG_CALL_SEQUENCE);
        fx.close_and_free();
    }

    #[test]
    fn rule_r14_leaked_at_uninit() {
        let mut e = VpuEngine::new(Policy::default());
        assert_eq!(e.init(false), RETCODE_SUCCESS);
        let mut d = VpuMemDesc { size: 4096, ..Default::default() };
        assert_eq!(e.io_get_phy_mem(&mut d), RETCODE_SUCCESS);
        assert_eq!(e.mem.active_count(), 1);
        assert_eq!(e.uninit(), RETCODE_FAILURE);
        assert_eq!(e.last_rule, Some(Rule::LeakedAtUninit));
    }

    #[test]
    fn rule_r15_invalid_param() {
        let mut e = VpuEngine::new(Policy::default());
        assert_eq!(e.init(false), RETCODE_SUCCESS);
        let mut d = VpuMemDesc { size: 0, ..Default::default() };
        assert_eq!(e.io_get_phy_mem(&mut d), RETCODE_INVALID_PARAM);
        assert_eq!(e.dec_close(999), RETCODE_INVALID_PARAM);
    }

    #[test]
    fn b_frame_reorder_out_of_order_and_no_free_buffer() {
        // High profile with refs=2 -> frame_buf_delay = 2, min_frame_buffer_count = 4.
        let mut fx = Fixture::open_with(768, 432, 14, 8, 2);
        let info = fx.init_and_register(0);
        assert_eq!(info.frame_buf_delay, 2);
        assert_eq!(info.pic_crop_rect, RectCrop { left: 0, top: 0, right: 754, bottom: 424 });

        // No BitBufferFlush here: header-only SPS from open_with must already have been consumed
        // in GetInitialInfo so the first StartOneFrame immediately decodes picture 10 into slot 0.
        let decode_order = [10u8, 40, 20, 30];
        let mut decoded_slots = Vec::new();
        let mut shown_slots = Vec::new();
        let mut shown_luma = Vec::new();
        for (n, &disp_key) in decode_order.iter().enumerate() {
            fx.feed_au(&[0, 0, 0, 1, 0x41, b'D', disp_key]);
            let out = fx.start_and_get();
            assert_eq!(out.decoding_success, 1);
            assert!(out.index_frame_decoded >= 0, "AU {n} must claim a slot at decode");
            decoded_slots.push(out.index_frame_decoded);
            if n < 2 {
                assert_eq!(out.index_frame_display, -3, "B-frame delay on AU {n}");
            } else {
                assert!(out.index_frame_display >= 0);
                shown_slots.push(out.index_frame_display);
                shown_luma.push(fx.slot_luma0(out.index_frame_display));
            }
        }
        // Decode slots: 10->slot 0, 40->slot 1, 20->slot 2, 30->slot 3.
        assert_eq!(decoded_slots, vec![0, 1, 2, 3]);
        // Display order [10, 20] MUST come out in THEIR OWN decode slots [0, 2] (NOT [0, 1]!),
        // keeping slot 1 (holding P-frame 40) intact until 40 is actually displayed!
        assert_eq!(shown_slots, vec![0, 2]);
        assert_eq!(shown_luma, vec![10, 20]);

        // All 4 slots are now occupied: slots 0, 2 are display_held; slots 1, 3 are waiting_display
        // (and slots 2, 3 are ref_held). Next AU must stall with no free slot AND preserve the AU!
        fx.feed_au(&[0, 0, 0, 1, 0x41, b'D', 50]);
        let out = fx.start_and_get();
        assert_eq!(out.index_frame_display, -3);
        assert_eq!(out.index_frame_decoded, -1);

        // Release slot 0 (already aged out of the 2-ref window) and feed AU 60: preserved AU 50
        // is decoded into slot 0, emitting picture 30 in its own decode slot 3!
        assert_eq!(fx.engine.dec_clr_disp_flag(fx.handle, 0), RETCODE_SUCCESS);
        fx.feed_au(&[0, 0, 0, 1, 0x41, b'D', 60]);
        let out = fx.start_and_get();
        assert_eq!(out.index_frame_decoded, 0);
        assert_eq!(out.index_frame_display, 3);
        assert_eq!(fx.slot_luma0(out.index_frame_display), 30);
        assert_eq!(out.dec_pic_width, 768);
        assert_eq!(out.dec_pic_height, 432);
        assert_eq!(out.dec_pic_crop, RectCrop { left: 0, top: 0, right: 754, bottom: 424 });

        // Release slot 2 (now aged out of refs since ref_queue=[3, 0]) and start again: preserved
        // AU 60 is decoded into slot 2, emitting P-frame 40 in its own decode slot 1!
        assert_eq!(fx.engine.dec_clr_disp_flag(fx.handle, 2), RETCODE_SUCCESS);
        let out = fx.start_and_get();
        assert_eq!(out.index_frame_decoded, 2);
        assert_eq!(out.index_frame_display, 1);
        assert_eq!(fx.slot_luma0(out.index_frame_display), 40);

        // Flush discards remaining buffered pictures (50, 60) so they do not appear after a seek.
        assert_eq!(fx.engine.dec_bit_buffer_flush(fx.handle), RETCODE_SUCCESS);
        assert_eq!(fx.engine.dec_update_bitstream_buffer(fx.handle, 0), RETCODE_SUCCESS);
        let out = fx.start_and_get();
        assert_eq!(out.index_frame_display, -1, "no stale pictures after BitBufferFlush");

        fx.close_and_free();
    }

    #[test]
    fn fault_injection_busy_and_hang() {
        // Busy fault lets vpu_Init succeed (simulating shared chip contention, not refusal)
        // and does not record an ABI violation under strict mode.
        let mut fx = Fixture::open_with(800, 432, 0, 8, 1);
        fx.init_and_register(0);
        fx.engine.set_policy(Policy { strict: true, fault: FaultMode::Busy });
        fx.feed_au(&[0, 0, 0, 1, 0x65, 0x88]);
        let out = fx.start_and_get();
        assert_eq!(out.decoding_success, 1);
        assert_eq!(fx.engine.last_rule, None);

        // Hang fault keeps vpu_IsBusy() == 1; SWReset without Update(0) is rejected even after a
        // hang, and Update(0) followed by SWReset recovers cleanly.
        fx.engine.set_policy(Policy { strict: false, fault: FaultMode::Hang });
        fx.feed_au(&[0, 0, 0, 1, 0x65, 0x88]);
        assert_eq!(fx.engine.dec_start_one_frame(fx.handle), RETCODE_SUCCESS);
        assert_eq!(fx.engine.is_busy(), 1);
        assert!(fx.engine.is_hung());
        assert_eq!(fx.engine.sw_reset(fx.handle), RETCODE_WRONG_CALL_SEQUENCE);
        assert_eq!(fx.engine.dec_update_bitstream_buffer(fx.handle, 0), RETCODE_SUCCESS);
        assert_eq!(fx.engine.sw_reset(fx.handle), RETCODE_SUCCESS);
        assert_eq!(fx.engine.is_busy(), 0);
        fx.close_and_free();
    }

    #[test]
    fn bitstream_ring_wrap_around_verifies_bytes_and_capacity() {
        let mut fx = Fixture::open_with(800, 432, 0, 8, 1);
        fx.init_and_register(0);
        assert_eq!(fx.engine.dec_bit_buffer_flush(fx.handle), RETCODE_SUCCESS);
        // Feed 16 x 64 KiB AUs across the 512 KiB ring (2 full wraps) with distinct first & last
        // bytes and verify each wrapped AU's exact bytes reach the decoder!
        for seq in 1u8..=16 {
            let mut payload = vec![0u8; 64 * 1024];
            payload[0] = seq.wrapping_mul(3);
            payload[64 * 1024 - 1] = seq.wrapping_mul(7);
            fx.feed_au(&payload);
            let out = fx.start_and_get();
            assert!(out.index_frame_display >= 0);
            let expected = payload[0].wrapping_add(payload[64 * 1024 - 1]).wrapping_add(seq);
            assert_eq!(
                fx.slot_luma0(out.index_frame_display),
                expected,
                "wrapped AU {seq} bytes must arrive intact"
            );
            assert_eq!(
                fx.engine.dec_clr_disp_flag(fx.handle, out.index_frame_display),
                RETCODE_SUCCESS
            );
        }
        // Attempting to overfill past (bs_size - 2049) across two updates is rejected.
        let half = vec![0x55; 300 * 1024];
        fx.feed_au(&half);
        assert_eq!(
            fx.engine.dec_update_bitstream_buffer(fx.handle, half.len() as i32),
            RETCODE_INVALID_PARAM
        );
        fx.close_and_free();
    }

    #[test]
    fn physical_addresses_are_reused_across_many_cycles() {
        let mut e = VpuEngine::new(Policy::default());
        assert_eq!(e.init(false), RETCODE_SUCCESS);
        let mut first_phy = 0;
        for cycle in 0..500 {
            let mut d = VpuMemDesc { size: 4 * 1024 * 1024, ..Default::default() };
            assert_eq!(e.io_get_phy_mem(&mut d), RETCODE_SUCCESS, "cycle {cycle}");
            if cycle == 0 {
                first_phy = d.phy_addr;
            } else {
                assert_eq!(d.phy_addr, first_phy, "freed physical address must be reused");
            }
            assert_eq!(e.io_free_phy_mem(&mut d), RETCODE_SUCCESS);
        }
        assert_eq!(e.uninit(), RETCODE_SUCCESS);
    }

    #[test]
    fn carplay_maps_guard_detects_cinemo_and_refuses_init() {
        let cinemo_maps =
            "76b00000-76b40000 r-xp 00000000 b3:02 123 /usr/lib/cinemo/libNmeVideoVPU.so\n";
        let player_maps = "76b00000-76b40000 r-xp 00000000 b3:02 456 /usr/lib/libvpu.so.4\n";
        assert!(maps_contains_cinemo_vpu(cinemo_maps));
        assert!(!maps_contains_cinemo_vpu(player_maps));

        let mut e = VpuEngine::new(Policy::default());
        assert_eq!(e.init(maps_contains_cinemo_vpu(cinemo_maps)), RETCODE_FAILURE);
        assert_eq!(e.init(maps_contains_cinemo_vpu(player_maps)), RETCODE_SUCCESS);
    }

    #[test]
    fn sps_parser_and_i420_to_nv12() {
        let sps = make_sps(800, 432, 0, 8, 2);
        let info = parse_sps(&sps).expect("sps");
        assert_eq!((info.coded_width, info.coded_height), (800, 432));
        assert_eq!(info.crop, RectCrop { left: 0, top: 0, right: 800, bottom: 424 });

        let y = [10u8, 20, 30, 40, 50, 60, 70, 80];
        let u = [100u8, 110];
        let v = [200u8, 210];
        let mut dy = [0u8; 8];
        let mut duv = [0u8; 4];
        i420_to_nv12(
            &I420Src { y: &y, y_stride: 4, u: &u, v: &v, uv_stride: 2, width: 4, height: 2 },
            &mut Nv12Dst { y: &mut dy, y_stride: 4, uv: &mut duv, uv_stride: 4 },
        );
        assert_eq!(dy, y);
        assert_eq!(duv, [100, 200, 110, 210]);
    }
}
