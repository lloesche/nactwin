# Software VPU (`libvpu.so.4`) for Test Machines

`guest/crates/soft-vpu` provides an opt-in software `/usr/lib/libvpu.so.4` for **test machines
only**. It implements the 22 C symbols of the head unit's i.MX6 VPU library on top of a
single-threaded scalar OpenH264 (`v2.7.0`) H.264 decoder with zero `libstdc++` dependency.

It is **off by default** and never enters `make guest`, `make runtime`, `make release`, or CI
artifacts. `make runtime` verifies after staging (including the copied QEMU directory) that no
`libvpu`, `openh264`, or `vpu_DecOpen` file or symbol is present in the release payload.

## Building and Installing on a Test Machine

1. Build the opt-in library (fetches OpenH264 `v2.7.0` and the pinned Zig toolchain via
   `nac-fetch`, builds OpenH264 in WSL, and links `libvpu.so` with `libvpu.LICENSE` beside it):
   ```sh
   make soft-vpu
   ```
   Output: `target/armv7-unknown-linux-gnueabi/release/libvpu.so` (and `libvpu.LICENSE` next to
   it).
2. Inject it into a headless test machine boot with `nac-boot`:
   ```sh
   nac-boot ... --payload /usr/lib/libvpu.so.4=target/armv7-unknown-linux-gnueabi/release/libvpu.so
   ```

## CarPlay Isolation

On `vpu_Init`, the library scans `/proc/self/maps` for `libNmeVideoVPU`. If present (or if
`/proc/self/maps` cannot be read), `vpu_Init` returns `-1` (`RETCODE_FAILURE`) so Cinemo
(CarPlay, Android Auto, media player) keeps its existing `libNmeVideoSW.so` fallback without
calling `libGAL.so`.

## Strict ABI Checking and Fault Injection

- **Strict mode is on by default:** any ABI or lifecycle violation is logged to `stderr` and
  aborts the process immediately. Set `NAC_VPU_STRICT=0` to log and return the error code
  instead.
- **Fault injection (`NAC_VPU_FAULT`):**
  - `NAC_VPU_FAULT=busy`: holds the shared VPU lock briefly on `vpu_DecStartOneFrame` so a
    picture waits, simulating contention from another process.
  - `NAC_VPU_FAULT=hang`: keeps `vpu_IsBusy()` returning `1` and `vpu_WaitForInt()` timing out
    until `vpu_SWReset()` is called.

## Differences from the Real i.MX6 Chip

- **DMA read speed:** `mxc_vpu.ko` maps `IOGetVirtMem` buffers as `pgprot_writecombine`
  (uncached CPU reads on Cortex-A9), whereas this library backs them with ordinary cached RAM.
- **DPB reference tracking:** OpenH264 does not expose its internal reference list, so slots
  remain reserved for the `max_num_ref_frames` most recently decoded pictures from the SPS in
  addition to reorder-delay and `vpu_DecClrDispFlag` display locks.
- **Inter-process lock:** except under `NAC_VPU_FAULT=busy`, the shared lock between separate
  processes is not emulated.
- **One instance per process:** only one open decoder handle per process is supported (the real
  chip supports up to 32).
- **`frameBufDelay` and `minFrameBufferCount` are estimates:** derived from SPS profile and
  `max_num_ref_frames` rather than full VUI/HRD bitstream restriction parsing.
- **`reorderEnable = 0`:** not emulated; display reordering is always enabled.
- **Pictures larger than `120 × 68` macroblocks:** not tested or supported beyond the 1080p
  default limit.
- **Interlaced streams:** not supported (progressive H.264 only).
- **Error-MB fault injection:** not implemented (real OpenH264 bitstream/reference errors are
  reported in `decodingSuccess` and `numOfErrMBs`, with concealment disabled).
- **Deviation in upstream OpenH264, cause unknown:** OpenH264 `v2.7.0` (identically on native x86_64 and
  ARM) can differ from `ffmpeg` by `1–3` on isolated pixels in a small fraction of B-frame
  pictures.
