//! EGL config attributes, translated between what clients ask for (window surfaces) and what
//! Mesa's surfaceless platform has (pbuffers only).

use alloc::vec::Vec;

pub const EGL_DONT_CARE: i32 = -1;
pub const EGL_NONE: i32 = 0x3038;
pub const EGL_SURFACE_TYPE: i32 = 0x3033;
pub const EGL_NATIVE_RENDERABLE: i32 = 0x302D;
pub const EGL_NATIVE_VISUAL_TYPE: i32 = 0x302F;
pub const EGL_SAMPLES: i32 = 0x3031;
pub const EGL_SAMPLE_BUFFERS: i32 = 0x3032;
pub const EGL_PBUFFER_BIT: i32 = 0x0001;
pub const EGL_WINDOW_BIT: i32 = 0x0004;

/// The attribute list (name, value pairs, ended by `EGL_NONE`) to pass to Mesa's
/// `eglChooseConfig` for a client's `attribs`, which is `attribs` without `EGL_NONE`.
///
/// Every surface here is a Mesa pbuffer read back with `glReadPixels`, so a request for window
/// surfaces (`EGL_WINDOW_BIT`, also the default when `EGL_SURFACE_TYPE` is missing) becomes one
/// for pbuffers, and other surface capabilities are dropped. Native windowing attributes don't
/// apply to Mesa, and multisampling (`EGL_SAMPLE_BUFFERS`, `EGL_SAMPLES`, requested by
/// `libWindowManagerLib.so` for LVDS2) is dropped so Mesa picks a single-sampled pbuffer:
/// OpenGL ES forbids `glReadPixels` on multisampled framebuffers and `virgl` leaks an MSAA
/// staging BO on every failed readback.
pub fn config_request(attribs: &[i32]) -> Vec<i32> {
    let mut request = Vec::with_capacity(attribs.len() + 3);
    let mut surface_type = None;
    for &[name, value] in attribs.as_chunks::<2>().0 {
        match name {
            EGL_SURFACE_TYPE => surface_type = Some(value),
            EGL_NATIVE_RENDERABLE | EGL_NATIVE_VISUAL_TYPE | EGL_SAMPLES | EGL_SAMPLE_BUFFERS => {}
            _ => request.extend([name, value]),
        }
    }
    let surface_type = match surface_type.unwrap_or(EGL_WINDOW_BIT) {
        EGL_DONT_CARE => EGL_DONT_CARE,
        _ => EGL_PBUFFER_BIT,
    };
    request.extend([EGL_SURFACE_TYPE, surface_type, EGL_NONE]);
    request
}

/// The `EGL_SURFACE_TYPE` a client is told for a Mesa config of type `mesa`: one with
/// pbuffers serves windows too.
pub fn reported_surface_type(mesa: i32) -> i32 {
    if mesa & EGL_PBUFFER_BIT != 0 { mesa | EGL_WINDOW_BIT } else { mesa }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EGL_RED_SIZE: i32 = 0x3024;
    const EGL_SWAP_BEHAVIOR_PRESERVED_BIT: i32 = 0x0400;

    #[test]
    fn windows_are_asked_for_as_pbuffers() {
        let window = [EGL_RED_SIZE, 8, EGL_SURFACE_TYPE, EGL_WINDOW_BIT];
        assert_eq!(
            config_request(&window),
            [EGL_RED_SIZE, 8, EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_NONE]
        );
        let preserved = [EGL_SURFACE_TYPE, EGL_WINDOW_BIT | EGL_SWAP_BEHAVIOR_PRESERVED_BIT];
        assert_eq!(config_request(&preserved), [EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_NONE]);
    }

    #[test]
    fn a_missing_surface_type_means_windows() {
        assert_eq!(config_request(&[]), [EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_NONE]);
    }

    #[test]
    fn dont_care_and_native_attributes() {
        let request = [
            EGL_SURFACE_TYPE,
            EGL_DONT_CARE,
            EGL_NATIVE_RENDERABLE,
            1,
            EGL_SAMPLE_BUFFERS,
            1,
            EGL_SAMPLES,
            4,
        ];
        assert_eq!(config_request(&request), [EGL_SURFACE_TYPE, EGL_DONT_CARE, EGL_NONE]);
    }

    #[test]
    fn pbuffer_configs_serve_windows() {
        assert_eq!(reported_surface_type(EGL_PBUFFER_BIT), EGL_PBUFFER_BIT | EGL_WINDOW_BIT);
        assert_eq!(reported_surface_type(0), 0);
    }
}
