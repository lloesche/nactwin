# GPU acceleration

The head unit renders its HMI (Qt Quick) and the TomTom navigation map with OpenGL ES 2.0 on an
i.MX6 Vivante GPU. The emulator offloads client rendering to the host PC's GPU through `virgl`
(Gallium3D command streaming over `virtio-gpu-gl-pci` to host `virglrenderer`) by default
(`Gpu::Auto`), and falls back automatically to Mesa's `softpipe` software renderer when the host
lacks a usable GPU path, reporting the fallback in the dashboard sidebar and in `nac-boot`.

## Architecture

| Layer | Software fallback | Default `virgl` path |
|---|---|---|
| QEMU display | `-display none` (+ `-vnc`) | `-display egl-headless` (+ `-vnc`) |
| QEMU GPU devices | `virtio-gpu-pci,xres=1600,yres=480` | 2D `virtio-gpu-pci,xres=1600,yres=480` (scanout) + 3D `virtio-gpu-gl-pci,max_outputs=1,xres=640,yres=480` (render node only; its 640×480 output is a placeholder that is never displayed) |
| Host renderer (Windows) | None (2D scanout only) | `libvirglrenderer-1.dll` + `libepoxy-0.dll` + bundled ANGLE (`libEGL.dll`, `libGLESv2.dll`) on Direct3D 11 |
| Host renderer (Linux) | None (2D scanout only) | Native `virglrenderer` on host EGL/DRM render node (no ANGLE required) |
| Guest kernel | `CONFIG_DRM_VIRTIO_GPU=y` (`/dev/fb0`) | Same kernel (`/dev/fb0` on 2D `card0`/`renderD128`, 3D `card1`/`renderD129`), `nac.gpu=virgl` |
| Guest DRM access | Not needed | `60-nac-emu-drm.rules` (`KERNEL=="renderD*", MODE="0666"`) for non-root services |
| Guest Mesa | `libgallium-24.3.4.so` (`softpipe`) | Same binary built with `-Dgallium-drivers=softpipe,virgl` |

### EGL color formats

The unit uses up to eight bits per color component. Both `eglGetConfigs` and
`eglChooseConfig` keep Mesa's ordering among configs that meet that limit, including
the primary map's RGB565 config. Filtering before filling the client's array matters
even when it asks for just one result. EGL color sizes are minima, and Mesa ranks
larger requested components first. An RGB888 request for the cluster can otherwise
select a ten-bit surface with a costly conversion on each RGBA byte readback.

### Split 2D scanout and 3D render node

When a single `virtio-gpu-gl-pci` device is used with `-display egl-headless` and ANGLE on Windows,
the guest kernel's `virtio_gpudrmfb` console framebuffer issues `VIRTIO_GPU_CMD_SET_SCANOUT` on a
2D `B8G8R8X8_UNORM` resource and QEMU rejects it (`VIRTIO_GPU_RESP_ERR_INVALID_PARAMETER`,
`0x1203`), leaving VNC and QMP `screendump` dark.

Attaching both devices avoids that path:

- `virtio-gpu-pci,xres=1600,yres=480` (2D) owns `/dev/fb0`, the Wayland compositor's dual-screen
  output (`libwlxs-sw-output.so`), VNC, and QMP `screendump`.
- `virtio-gpu-gl-pci,max_outputs=1,xres=640,yres=480` (3D) provides the `virgl` DRM render node
  (`/dev/dri/renderD129`). Passing `max_outputs=0` crashes Windows QEMU on startup, and tiny
  resolutions such as `64x64` fall back to a 5120×2160 EDID; `max_outputs=1,xres=640,yres=480`
  initializes cleanly.
- On `EGL_PLATFORM_SURFACELESS_MESA`, Mesa scans `/dev/dri/renderD*`, skips the 2D-only
  `renderD128`, and opens `renderD129` on `virgl`.

### Host graphics stack and fallback

- **Windows:** Bundled QEMU 11.x (`qemu-system-x86_64.exe`) ships `virtio-gpu-gl-pci`,
  `-display egl-headless`, `libvirglrenderer-1.dll` (1.3.0), and `libepoxy-0.dll`. `libepoxy-0.dll`
  loads `libEGL.dll` and `libGLESv2.dll` dynamically via `LoadLibraryA`. When `NAC_ANGLE_DIR` is
  set (for example in `local.mk`, pointing to the MSYS2 `mingw-w64-clang-x86_64-angleproject`
  prefix), `make runtime` bundles ANGLE's `libEGL.dll`, `libGLESv2.dll`, and its
  `share/licenses/angleproject/` folder (BSD-3-Clause `LICENSE` and any third-party notices) into
  `qemu/licenses/angle/` alongside QEMU. QEMU's Windows EGL helper initializes ANGLE on Direct3D
  11 (`egl_init_d3d11_device`); forcing `ANGLE_DEFAULT_PLATFORM=vulkan` crashes on startup because
  the helper queries the D3D11 device handle. On a Windows host with no hardware Direct3D 11
  adapter (a VM without GPU passthrough, headless RDP, or a missing GPU driver), ANGLE falls back
  to Microsoft's WARP software rasterizer (`Microsoft Basic Render Driver`), which runs on the host
  CPU even though `virgl` stays active.
- **Linux:** QEMU's `egl-headless` and `virglrenderer` use the host's native Mesa/EGL and DRM
  render node directly, without ANGLE or Direct3D 11 translation.
- **Detection and fallback:** [`crates/nac-emu/src/gpu.rs`](../crates/nac-emu/src/gpu.rs) probes
  the QEMU backend (`Gpu::check_supported`) for `virtio-gpu-gl-pci` and, on Windows, verifies that
  `libEGL.dll` and `libGLESv2.dll` are present next to QEMU or on `PATH`. Under the default
  `Gpu::Auto`, a failed probe or a QEMU startup exit whose log reports an `egl-headless` / EGL /
  `virgl` initialisation error falls back automatically to `Renderer::Software`, exposing the
  reason (including the matching QEMU log line) through `Machine::gpu_fallback()` so `nac-boot`
  prints it and the `nactwin` dashboard shows a sidebar notice. Passing `--gpu virgl` fails with
  the reason instead of falling back; `--gpu software` forces `softpipe`.
- **Alternatives ruled out:** The Windows `libvirglrenderer-1.dll` has no Vulkan or Venus support
  compiled in, and `virtio-gpu-rutabaga` (gfxstream) is absent from bundled QEMU.

### Guest kernel, Mesa, and `soft-gpu`

- **Kernel:** [`emu/kernel/nac-x86.config`](../emu/kernel/nac-x86.config) enables `CONFIG_DRM`,
  `CONFIG_DRM_VIRTIO_GPU`, `CONFIG_DRM_VIRTIO_GPU_KMS`, and `CONFIG_DRM_FBDEV_EMULATION`. On the
  3D `virtio-gpu-gl-pci` device the kernel reports `features: +virgl +edid -resource_blob
  -host_visible`, `features: +context_init`, `number of scanouts: 1`, and 2 cap sets (v1 and v2).
- **Mesa:** [`guest/crates/soft-gpu/mesa/build.sh`](../guest/crates/soft-gpu/mesa/build.sh) builds
  Mesa 24.3.4 for ARMv7 soft-float EABI and EGLIBC 2.11 with `-Dgallium-drivers=softpipe,virgl`
  (growing `libgallium` by ~139 KiB, maximum glibc symbol version `GLIBC_2.8`), applies every
  `*.patch` in `guest/crates/soft-gpu/mesa/` via `git apply`, and rebuilds cleanly whenever
  options or patches change.
- **Policy selection and visibility:** When the host enables `virgl`, `nac-emu` appends
  `nac.gpu=virgl` to the kernel command line (before user `kernel_args`, so user overrides win).
  [`soft-gpu`](../guest/crates/soft-gpu/src/mesa.rs) reads `/proc/cmdline` once at `libEGL`
  initialization and sets `LIBGL_ALWAYS_SOFTWARE=0` (without overwriting a caller-provided
  override) when `nac.gpu=virgl` is present, or `1` otherwise. Every client logs its active
  `GL_RENDERER` and `GL_VERSION` once per process at the normal log level (without needing
  `SOFT_GPU_TRACE`), making any guest-side fallback to `softpipe` or host-side ANGLE fallback to
  WARP (`Microsoft Basic Render Driver`) immediately visible in the journal.
- **Vivante direct textures:** `GL_VIV_direct_texture` (`glTexDirectVIV`, `glTexDirectVIVMap`,
  `glTexDirectInvalidateVIV`) uploads RGB565 and UYVY frames into Mesa's textures via standard
  `glTexImage2D`, working identically on `virgl` and `softpipe`.

## Windows ANGLE readback stall and Mesa patch

Unpatched `virgl` on Windows 11 with ANGLE D3D11 and an NVIDIA GPU stalls for
2.65–4.0 s on every `glReadPixels` (regardless of rectangle size: 1×1 stalls as long as 800×480)
and on any `glFinish()` submitted after a draw-less transfer.

QEMU `-trace virtio_gpu_*` timestamps and `libvirglrenderer-1.dll` inspection isolate the cause:

1. `VIRTIO_GPU_CMD_TRANSFER_FROM_HOST_3D` (`glReadPixels`) finishes in ~1.1 ms on host ANGLE
   D3D11, draining the D3D11 immediate context.
2. `vrend_renderer_create_fence` then creates a fence with `glFenceSync`
   (`ID3D11DeviceContext::End(D3D11_QUERY_EVENT)`) and `glFlush()` on that now-empty D3D11 command
   buffer.
3. `vrend_renderer_check_fences` polls the fence with `glClientWaitSync(sync, 0, 0)`
   (`D3D11_ASYNC_GETDATA_DONOTFLUSH`).
4. On Windows ANGLE D3D11 + NVIDIA, an event query ended on an empty D3D11 command buffer is not
   submitted to the GPU by `glFlush()` and waits 2.65–4.0 s until the driver's idle flush fires.

### Why the workaround lives in guest Mesa

`virglrenderer` already calls `glFlush()` after `glFenceSync`, so another host-side `glFlush()`
does not help. Polling fences with `GL_SYNC_FLUSH_COMMANDS_BIT` in `vrend_renderer_check_fences`
(which makes ANGLE call `ID3D11DeviceContext::GetData` without `D3D11_ASYNC_GETDATA_DONOTFLUSH`)
was not tested in a custom Windows `libvirglrenderer-1.dll` build and is the proper upstream fix
for `virglrenderer`; patching ANGLE would require maintaining and shipping a custom Chromium ANGLE
build instead of the stock MSYS2 binaries. Because `soft-gpu` already compiles Mesa from source, a
small Mesa patch keeps stock upstream QEMU, `virglrenderer`, and ANGLE untouched. Remove this
patch once the bundled `virglrenderer` polls fences with `GL_SYNC_FLUSH_COMMANDS_BIT`.

[`guest/crates/soft-gpu/mesa/virgl-angle-fence-kick.patch`](../guest/crates/soft-gpu/mesa/virgl-angle-fence-kick.patch)
adds two private 1×1 `RGBA8` scratch textures (`fence_kick_src` and `fence_kick_dst`) to
`virgl_context`. It emits a 1×1 blit from `fence_kick_src` to `fence_kick_dst` right after
`COPY_TRANSFER3D` in `virgl_staging_read_map` (flushing first if the command buffer lacks room for
both commands) and before any draw-less fence flush in `virgl_flush_eq`, so the host ANGLE D3D11
context is non-empty when `vrend_renderer_create_fence` ends its event query.

- **Hosts affected:** Observed on Windows 11 with ANGLE D3D11 on an NVIDIA GPU (a driver idle-flush
  stall of ~2.65 s on `glReadPixels` and ~4.0 s on draw-less `glFinish`).
- **Behavior elsewhere:** A 1×1 GPU blit between two private textures is a standard, well-defined
  `virgl` command with negligible cost on hosts that do not exhibit the D3D11 bug. Verified on a
  Linux host (archived `system-emulation` baseline with stock `qemu-system-arm`, native
  `virglrenderer` and no ANGLE): 800×480
  `glReadPixels` runs in 2.46–2.57 ms, 1×1 readback in 0.91–1.32 ms, and draw-less PBO
  `glFinish()` in 0.55 ms with zero errors.

## Firmware OpenGL ES usage and extension coverage

The firmware's Wayland clients (Qt Quick, WebKit, TomTom `GenKit` and `NavigationApp`, phone
projections) all target OpenGL ES 2.0 (139 core ES 2.0 `gl*` symbols, 24 EGL 1.4 symbols, and the
four `GL_VIV_direct_texture` entry points). On `virgl` (over ANGLE D3D11), Mesa exposes OpenGL ES
2.0 with 82 extensions, whereas `softpipe` exposes OpenGL ES 3.1.

- **Covered by `virgl`:** `GL_EXT_texture_format_BGRA8888`, `GL_OES_depth24`,
  `GL_OES_packed_depth_stencil`, `GL_OES_vertex_array_object`, `GL_OES_mapbuffer`,
  `GL_OES_element_index_uint`, `GL_OES_texture_npot`, `GL_EXT_texture_filter_anisotropic`,
  `GL_EXT_discard_framebuffer`, `GL_EXT_multisampled_render_to_texture`, `GL_EXT_read_format_bgra`,
  `GL_NV_pixel_buffer_object`, `GL_OES_compressed_ETC1_RGB8_texture`,
  `GL_EXT_texture_compression_s3tc`, `GL_EXT_texture_compression_dxt1`, `GL_EXT_draw_buffers`,
  `GL_EXT_frag_depth`, `GL_EXT_unpack_subimage`, `GL_OES_EGL_image_external`, `GL_OES_rgb8_rgba8`,
  `GL_OES_standard_derivatives`, `GL_OES_texture_float`, `GL_OES_texture_half_float`, and
  `GL_OES_get_program_binary`.
- **Absent from `virgl` (optional or desktop/vendor aliases):** `GL_EXT_framebuffer_blit`,
  `GL_EXT_framebuffer_multisample` (optional in `Qt5Quick`), `GL_EXT_shader_texture_lod` (optional
  in TomTom `libMapViewer2.so`), WebKit optional `GL_ANGLE_*`/`GL_IMG_*`/`GL_EXT_robustness`, and
  desktop `GL_ARB_*` aliases. `GL_VIV_direct_texture` is provided by `soft-gpu`.

## Measured performance

### Microbenchmark (800×480 spinning triangle, archived 4-core ARMv7 TCG baseline)

| Host & renderer | Render + `glFinish()` | 800×480 `glReadPixels` | 1×1 `glReadPixels` | Draw-less PBO `glFinish()` |
|---|---:|---:|---:|---:|
| Windows (RTX 5080), `softpipe` | 391.3 ms | 498.7 ms (5.8 ms readback) | — | — |
| Windows (RTX 5080), `virgl` unpatched | 7.48 ms | 2,681 ms | 2,658 ms | 4,011 ms |
| Windows (RTX 5080), `virgl` + fence-kick patch | 2.4–4.0 ms | 7.36 ms (364× faster) | 2.64 ms (1,000× faster) | 2.43–2.62 ms (1,600× faster) |
| Linux host (native `virglrenderer`, no ANGLE) + patch | — | 2.46–2.57 ms | 0.91–1.32 ms | 0.55 ms |

Both `virgl` and `softpipe` produce bit-identical verification pixels. Because a single triangle
does little shading, the microbenchmark primarily measures command-stream round-trip and readback
latency rather than complex scene shading.

### Real firmware workloads (`eglSwapBuffers` wall time, Windows RTX 5080)

Measured inside the booted NAC firmware via `SOFT_GPU_TRACE=1` with `soft-gpu` reporting
`virgl (ANGLE (NVIDIA, NVIDIA GeForce RTX 5080 ...)), OpenGL ES 2.0 Mesa 24.3.4` versus
`softpipe, OpenGL ES 3.1 Mesa 24.3.4`:

| Firmware client & workload | `softpipe` | `virgl` (RTX 5080) | Speedup |
|---|---:|---:|---:|
| `RadioApp` (Qt Quick FM slider drag, steady median) | 202.0 ms (~5 FPS, n=4) | 16.0 ms (~60 FPS, n=26) | 12.6× |
| `HMIInternalApplication` (steady median / 1st frame) | 129.5 ms / 1,571 ms | 42.0 ms / 241 ms | 3.1× / 6.5× |
| TomTom `GenKit` (3D map engine, n=13) | did not reach 1st swap in 3.5 min | 54.5 ms steady median (min 15 ms) | — |
| TomTom `NavigationApp` (navigation UI, n=7) | did not reach 1st swap in 3.5 min | 68.0 ms steady median (min 17 ms) | — |

All four firmware graphics processes (`HMIInternalApplication`, `RadioApp`, `GenKit`, and
`NavigationApp`) render through `virgl` on the host GPU while both 800×480 displays remain live on
the 2D `virtio-gpu-pci` scanout.

## Status and limitations

- **Verified:** Windows 11 with ANGLE D3D11 on an NVIDIA GPU (firmware HMI, TomTom
  `GenKit`/`NavigationApp`, `GL_VIV_direct_texture`, standalone runtime with bundled ANGLE, and
  missing-ANGLE fallback) and on a Linux host against the archived `system-emulation` baseline
  (stock `qemu-system-arm` with native `virglrenderer`, no ANGLE).
- **Not yet tested:** non-NVIDIA Windows GPUs (Intel, AMD) under ANGLE D3D11, and macOS hosts.
- **Not yet wired:** `nactwin` always uses `Gpu::Auto` and has no UI toggle to force software
  rendering (use `nac-boot --gpu software` for CLI overrides).
