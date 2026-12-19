//! How the machine's virtio-gpu devices are backed on the host.
//!
//! By default ([`Gpu::Auto`]) the emulator enables host-GPU 3D acceleration ([`Renderer::Virgl`])
//! when the selected QEMU build and host libraries support it, and falls back to software
//! rendering ([`Renderer::Software`]) otherwise.
//!
//! With [`Renderer::Virgl`], QEMU keeps the 2D `virtio-gpu-pci` framebuffer (`1600×480` on
//! console 0, driving `/dev/fb0`, VNC, and QMP `screendump`) and attaches a second
//! `virtio-gpu-gl-pci` device with `-display egl-headless` for guest OpenGL ES rendering via
//! Mesa's `virgl` driver. Keeping scanout on the 2D device avoids Windows ANGLE's `SET_SCANOUT`
//! failure (`0x1203`) on 2D fbdev resources while letting Mesa discover the 3D render node
//! automatically.

use std::str::FromStr;

use crate::{Context, Error, QemuBackend, os};

/// QEMU 3D device type required for host-GPU acceleration.
const GL_DEVICE: &str = "virtio-gpu-gl-pci";

/// Kernel command-line token telling guest `soft-gpu` that a host-accelerated `virgl` render node
/// is attached.
pub(crate) const KERNEL_ARG_VIRGL: &str = "nac.gpu=virgl";

/// User preference for how the emulated machine's graphics are rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Gpu {
    /// Use host-GPU acceleration (`virgl`) when supported, else fall back to [`Self::Software`].
    #[default]
    Auto,
    /// Require host-accelerated 3D rendering (`-display egl-headless`, 2D scanout +
    /// `virtio-gpu-gl-pci`).
    Virgl,
    /// Software rendering only (`-display none`, 2D `virtio-gpu-pci` framebuffer).
    Software,
}

/// The resolved concrete graphics backend used to launch QEMU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Renderer {
    /// Host-accelerated 3D rendering over `virtio-gpu-gl-pci` and `virglrenderer`.
    Virgl,
    /// Software rendering only (`softpipe` in the guest; 2D scanout only in QEMU).
    Software,
}

/// Result of resolving a [`Gpu`] preference against a [`QemuBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedGpu {
    pub renderer: Renderer,
    pub fallback: Option<String>,
}

impl Gpu {
    /// Checks whether `backend` can run host-GPU acceleration and resolves this preference to a
    /// concrete [`Renderer`].
    ///
    /// Fails with [`Error::Config`] only when [`Gpu::Virgl`] was explicitly requested and is not
    /// supported by `backend` or the host environment.
    pub(crate) fn check_supported(self, backend: &QemuBackend) -> Result<ResolvedGpu, Error> {
        if self == Self::Software {
            return Ok(ResolvedGpu { renderer: Renderer::Software, fallback: None });
        }
        match probe_virgl(backend)? {
            None => Ok(ResolvedGpu { renderer: Renderer::Virgl, fallback: None }),
            Some(reason) if self == Self::Auto => {
                Ok(ResolvedGpu { renderer: Renderer::Software, fallback: Some(reason) })
            }
            Some(reason) => Err(Error::Config(format!("GPU mode virgl is unavailable: {reason}"))),
        }
    }
}

impl Renderer {
    /// Whether QEMU's log says that host-GPU (`egl-headless` / EGL / `virgl`) initialisation
    /// failed: returns the first matching trimmed log line so [`Gpu::Auto`] retries on software
    /// only for GPU startup failures (not a bad kernel or unrelated QEMU option).
    pub(crate) fn failed_in(self, qemu_log: &str) -> Option<&str> {
        if self != Self::Virgl {
            return None;
        }
        const MARKERS: &[&str] = &[
            "egl:",
            "egl-headless",
            "libEGL",
            "libGLESv2",
            "No provider of egl",
            "eglInitialize",
            "EGL ",
            " EGL",
            "virgl could not",
            "virglrenderer",
            "virtio-gpu-gl",
            "epoxy",
        ];
        qemu_log
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && MARKERS.iter().any(|marker| line.contains(marker)))
    }
}

impl FromStr for Gpu {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "auto" => Ok(Self::Auto),
            "virgl" => Ok(Self::Virgl),
            "software" => Ok(Self::Software),
            _ => Err(format!("{value:?}: expected auto, virgl or software")),
        }
    }
}

/// Optional kernel command-line argument enabling hardware rendering in guest `soft-gpu`.
pub(crate) const fn kernel_arg(renderer: Renderer) -> Option<&'static str> {
    match renderer {
        Renderer::Virgl => Some(KERNEL_ARG_VIRGL),
        Renderer::Software => None,
    }
}

/// The QEMU arguments setting the display backend and virtio-gpu device(s) for `renderer` at
/// `width`×`height`. Disables q35's default VGA adapter (`-vga none`) so the 2D `virtio-gpu-pci`
/// device is console 0 (driving `/dev/fb0`, VNC and QMP `screendump`).
pub(crate) fn qemu_args(renderer: Renderer, (width, height): (u32, u32)) -> Vec<String> {
    let display = match renderer {
        Renderer::Virgl => "egl-headless",
        Renderer::Software => "none",
    };
    let mut args = vec![
        "-vga".into(),
        "none".into(),
        "-display".into(),
        display.into(),
        "-device".into(),
        format!("virtio-gpu-pci,xres={width},yres={height}"),
    ];
    if renderer == Renderer::Virgl {
        // Minimal dummy scanout on the 3D device: display output stays on the 2D device above.
        args.extend(["-device".into(), format!("{GL_DEVICE},max_outputs=1,xres=640,yres=480")]);
    }
    args
}

/// Returns `Ok(None)` when `backend` and the host libraries can run `virtio-gpu-gl-pci`, or
/// `Ok(Some(reason))` describing why host-GPU acceleration is unavailable.
fn probe_virgl(backend: &QemuBackend) -> Result<Option<String>, Error> {
    if !backend.has_device(GL_DEVICE).context(|| format!("checking QEMU for {GL_DEVICE}"))? {
        return Ok(Some(format!("QEMU lacks {GL_DEVICE}")));
    }
    Ok(os::check_host_gl_libraries(&backend.qemu_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virgl_renderer_uses_dual_2d_plus_gl_devices_and_kernel_arg() {
        assert_eq!(Gpu::default(), Gpu::Auto);
        assert_eq!(kernel_arg(Renderer::Virgl), Some(KERNEL_ARG_VIRGL));
        assert_eq!(kernel_arg(Renderer::Software), None);
        assert_eq!(
            qemu_args(Renderer::Virgl, (1600, 480)),
            [
                "-vga",
                "none",
                "-display",
                "egl-headless",
                "-device",
                "virtio-gpu-pci,xres=1600,yres=480",
                "-device",
                "virtio-gpu-gl-pci,max_outputs=1,xres=640,yres=480",
            ]
        );
    }

    #[test]
    fn software_renderer_uses_only_the_2d_virtio_gpu() {
        assert_eq!(
            qemu_args(Renderer::Software, (1600, 480)),
            ["-vga", "none", "-display", "none", "-device", "virtio-gpu-pci,xres=1600,yres=480"]
        );
    }

    #[test]
    fn parses_valid_names_and_rejects_unknown_ones() {
        assert_eq!("auto".parse::<Gpu>(), Ok(Gpu::Auto));
        assert_eq!("virgl".parse::<Gpu>(), Ok(Gpu::Virgl));
        assert_eq!("software".parse::<Gpu>(), Ok(Gpu::Software));
        assert!("venus".parse::<Gpu>().is_err());
        assert!("".parse::<Gpu>().is_err());
    }

    #[test]
    fn failed_in_matches_gpu_startup_errors_and_ignores_unrelated_failures() {
        let egl_log = "qemu-system-x86_64: egl: no drm render node available\n";
        assert_eq!(
            Renderer::Virgl.failed_in(egl_log),
            Some("qemu-system-x86_64: egl: no drm render node available")
        );
        assert_eq!(Renderer::Software.failed_in(egl_log), None);

        let display_log = "qemu-system-x86_64: Display 'egl-headless' is not available.\n";
        assert_eq!(
            Renderer::Virgl.failed_in(display_log),
            Some("qemu-system-x86_64: Display 'egl-headless' is not available.")
        );

        let angle_log = "qemu-system-x86_64: Failed to initialize EGL display\n";
        assert_eq!(
            Renderer::Virgl.failed_in(angle_log),
            Some("qemu-system-x86_64: Failed to initialize EGL display")
        );

        let gles_log = "Couldn't open libGLESv2.dll\n";
        assert_eq!(Renderer::Virgl.failed_in(gles_log), Some("Couldn't open libGLESv2.dll"));

        let epoxy_log = "No provider of eglGetPlatformDisplay found\n";
        assert_eq!(
            Renderer::Virgl.failed_in(epoxy_log),
            Some("No provider of eglGetPlatformDisplay found")
        );

        let unrelated = "qemu-system-x86_64: could not load kernel '/tmp/EGL/bzImage'\n\
                         virtio_gpu_virgl_process_cmd: ctrl 0x103, error 0x1203\n";
        assert_eq!(Renderer::Virgl.failed_in(unrelated), None);
    }
}
