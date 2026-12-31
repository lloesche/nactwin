//! Exported C ABI entry points matching the 22 symbols of `/usr/lib/libvpu.so.4`.
//!
//! All pointer arguments follow the standard `libvpu.so.4` C ABI contract (non-null pointers must
//! be valid for the duration of the call; null pointers are rejected with `RETCODE_INVALID_PARAM`).
#![allow(clippy::missing_safety_doc)]

use core::ffi::{c_int, c_void};

use crate::abi::*;
use crate::checks::{Policy, is_cinemo_or_unreadable_maps};
use crate::engine::VpuEngine;

#[cfg(all(target_arch = "arm", target_os = "linux"))]
use guest_runtime::sync::Lock;

#[cfg(not(all(target_arch = "arm", target_os = "linux")))]
struct Lock<T>(std::sync::Mutex<T>);

#[cfg(not(all(target_arch = "arm", target_os = "linux")))]
impl<T> Lock<T> {
    const fn new(v: T) -> Self {
        Self(std::sync::Mutex::new(v))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

static ENGINE: Lock<VpuEngine> =
    Lock::new(VpuEngine::new(Policy { strict: true, fault: crate::checks::FaultMode::None }));

fn with_engine<R>(f: impl FnOnce(&mut VpuEngine) -> R) -> R {
    let mut guard = ENGINE.lock();
    f(&mut guard)
}

fn fail_null(msg: &'static str, ret: RetCode) -> RetCode {
    with_engine(|e| e.fail_param(msg, ret))
}

fn handle_id(handle: DecHandle) -> usize {
    handle as usize
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_Init(_callback: *mut c_void) -> RetCode {
    let policy = Policy::from_env();
    let refuse = is_cinemo_or_unreadable_maps();
    with_engine(|e| {
        e.set_policy(policy);
        e.init(refuse)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_UnInit() {
    with_engine(|e| {
        let _ = e.uninit();
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_GetVersionInfo(verinfo: *mut VpuVersionInfo) -> RetCode {
    if verinfo.is_null() {
        return fail_null("vpu_GetVersionInfo: null verinfo", RETCODE_INVALID_PARAM);
    }
    // SAFETY: caller provides a writable `VpuVersionInfo`.
    with_engine(|e| e.get_version_info(unsafe { &mut *verinfo }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn IOGetPhyMem(buff: *mut VpuMemDesc) -> RetCode {
    if buff.is_null() {
        return fail_null("IOGetPhyMem: null vpu_mem_desc", RETCODE_INVALID_PARAM);
    }
    // SAFETY: caller provides a writable `VpuMemDesc`.
    with_engine(|e| e.io_get_phy_mem(unsafe { &mut *buff }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn IOFreePhyMem(buff: *mut VpuMemDesc) -> RetCode {
    if buff.is_null() {
        return fail_null("IOFreePhyMem: null vpu_mem_desc", RETCODE_INVALID_PARAM);
    }
    // SAFETY: caller provides a writable `VpuMemDesc`.
    with_engine(|e| e.io_free_phy_mem(unsafe { &mut *buff }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn IOGetVirtMem(buff: *mut VpuMemDesc) -> c_int {
    if buff.is_null() {
        return fail_null("IOGetVirtMem: null vpu_mem_desc", RETCODE_FAILURE);
    }
    // SAFETY: caller provides a writable `VpuMemDesc`.
    with_engine(|e| e.io_get_virt_mem(unsafe { &mut *buff }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn IOFreeVirtMem(buff: *mut VpuMemDesc) -> RetCode {
    if buff.is_null() {
        return fail_null("IOFreeVirtMem: null vpu_mem_desc", RETCODE_INVALID_PARAM);
    }
    // SAFETY: caller provides a writable `VpuMemDesc`.
    with_engine(|e| e.io_free_virt_mem(unsafe { &mut *buff }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_DecOpen(
    p_handle: *mut DecHandle,
    pop: *const DecOpenParam,
) -> RetCode {
    if p_handle.is_null() || pop.is_null() {
        return fail_null("vpu_DecOpen: null handle or DecOpenParam", RETCODE_INVALID_PARAM);
    }
    // SAFETY: caller provides valid pointers.
    match with_engine(|e| e.dec_open(unsafe { &*pop })) {
        Ok(id) => {
            // SAFETY: `p_handle` is non-null and writable.
            unsafe { *p_handle = id as DecHandle };
            RETCODE_SUCCESS
        }
        Err(rc) => rc,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_DecClose(handle: DecHandle) -> RetCode {
    with_engine(|e| e.dec_close(handle_id(handle)))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_DecSetEscSeqInit(handle: DecHandle, escape: c_int) -> RetCode {
    with_engine(|e| e.dec_set_esc_seq_init(handle_id(handle), escape))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_DecGetInitialInfo(
    handle: DecHandle,
    info: *mut DecInitialInfo,
) -> RetCode {
    if info.is_null() {
        return fail_null("vpu_DecGetInitialInfo: null DecInitialInfo", RETCODE_INVALID_PARAM);
    }
    // SAFETY: caller provides a writable 208-byte `DecInitialInfo`.
    with_engine(|e| e.dec_get_initial_info(handle_id(handle), unsafe { &mut *info }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_DecRegisterFrameBuffer(
    handle: DecHandle,
    buf_array: *mut FrameBuffer,
    num: c_int,
    stride: c_int,
    buf_info: *mut DecBufInfo,
) -> RetCode {
    if buf_array.is_null() || buf_info.is_null() || num <= 0 {
        return fail_null(
            "vpu_DecRegisterFrameBuffer: null pointer or non-positive num",
            RETCODE_INVALID_PARAM,
        );
    }
    // SAFETY: caller provides `num` FrameBuffers and a writable 28-byte `DecBufInfo`.
    let bufs = unsafe { core::slice::from_raw_parts(buf_array, num as usize) };
    let info = unsafe { &mut *buf_info };
    with_engine(|e| e.dec_register_frame_buffer(handle_id(handle), bufs, stride, info))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_DecGetBitstreamBuffer(
    handle: DecHandle,
    pa_rd_ptr: *mut u32,
    pa_wr_ptr: *mut u32,
    size: *mut u32,
) -> RetCode {
    if pa_rd_ptr.is_null() || pa_wr_ptr.is_null() || size.is_null() {
        return fail_null("vpu_DecGetBitstreamBuffer: null output pointer", RETCODE_INVALID_PARAM);
    }
    match with_engine(|e| e.dec_get_bitstream_buffer(handle_id(handle))) {
        Ok((rd, wr, sp)) => {
            // SAFETY: non-null output pointers checked above.
            unsafe {
                *pa_rd_ptr = rd;
                *pa_wr_ptr = wr;
                *size = sp;
            }
            RETCODE_SUCCESS
        }
        Err(rc) => rc,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_DecUpdateBitstreamBuffer(handle: DecHandle, size: c_int) -> RetCode {
    with_engine(|e| e.dec_update_bitstream_buffer(handle_id(handle), size))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_DecStartOneFrame(handle: DecHandle, _param: *mut DecParam) -> RetCode {
    with_engine(|e| e.dec_start_one_frame(handle_id(handle)))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_WaitForInt(timeout_in_milliseconds: c_int) -> c_int {
    // Release the mutex before sleeping so concurrent callers never block on it.
    let hung = with_engine(|e| e.wait_for_int_step());
    if hung {
        let ms = timeout_in_milliseconds.clamp(1, 200) as u32;
        crate::checks::sleep_ms(ms);
        -1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_IsBusy() -> c_int {
    with_engine(|e| e.is_busy())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_DecGetOutputInfo(
    handle: DecHandle,
    info: *mut DecOutputInfo,
) -> RetCode {
    if info.is_null() {
        return fail_null("vpu_DecGetOutputInfo: null DecOutputInfo", RETCODE_INVALID_PARAM);
    }
    // SAFETY: caller provides a writable 364-byte `DecOutputInfo`.
    with_engine(|e| e.dec_get_output_info(handle_id(handle), unsafe { &mut *info }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_DecClrDispFlag(handle: DecHandle, index: c_int) -> RetCode {
    with_engine(|e| e.dec_clr_disp_flag(handle_id(handle), index))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_DecBitBufferFlush(handle: DecHandle) -> RetCode {
    with_engine(|e| e.dec_bit_buffer_flush(handle_id(handle)))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_DecGiveCommand(
    handle: DecHandle,
    cmd: c_int,
    _param: *mut c_void,
) -> RetCode {
    with_engine(|e| e.dec_give_command(handle_id(handle), cmd))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vpu_SWReset(handle: DecHandle, _index: c_int) -> RetCode {
    with_engine(|e| e.sw_reset(handle_id(handle)))
}
