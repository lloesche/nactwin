# winston output-plugin ABI (for a software replacement of `libwlxs-viv-output.so`)

Reverse-engineered from the NAC (i.MX6, ARMv7, armel soft-float EABI, EGLIBC 2.11) binaries in
`data/work/re/winston/`: `winston` (non-PIE, base 0x8000), `libwlxs-viv-output.so` (PIC),
`libwlxs-ivi.so`. winston is "0.13.2 161130", a Weston derivative by XS Embedded.

Conventions:

* **Addresses.** winston addresses are real VAs. For `libwlxs-viv-output.so`, addresses are
  **Ghidra addresses = file VA + 0x10000** (as in `decomp/*.so.c`). Example: `wlxs_viv_output_plugin_init`
  is dynsym 0x4504, Ghidra 0x14504.
* **Confidence.** **[C]** = confirmed from code or data (decompilation, disassembly or raw bytes).
  **[I]** = inferred from strong evidence (names in assert strings, consistent use). **[U]** = unverified guess.
* All integers are 32-bit. Pointers are 4 bytes. Calls use plain AAPCS (soft-float, base standard): arguments 1-4
  go in r0-r3 and the rest on the stack. No floats cross the interface. In Rust, `extern "C"` on
  `armv7-unknown-linux-gnueabi` matches.
* `wl_list` is `{prev, next}` (8 bytes). `wl_listener` is `{link, notify}` (12 bytes). `wl_array` is
  `{size, alloc, data}` (12 bytes).
* Fixed-point: view geometry uses 24.8 fixed point (`wl_fixed_t`, value×256).

There are two layers inside `libwlxs-viv-output.so`. Only the first one is winston's ABI:

1. The generic **fb-output layer** (`wlxs-fb-output.c`). It owns fbdev, outputs, the repaint state machine,
   the vsync worker and the per-view draw logic, and fills the **output implementation table**
   (`output->implementation`) that winston calls.
2. The **Vivante backend** (`wlxs-viv-output.c`). It is a private "blitter" vtable used only by layer 1.
   It is documented in §2.3 because it defines the exact blit semantics a software blitter must reproduce.

A replacement must implement layer 1's contract towards winston. Its internals can differ.

---

## 1. Plugin entry points

### 1.1 Loading (winston `FUN_0000e518`, the loader around `0xe540`..`0xe798`)

The order is confirmed **[C]**:

1. Read the config key `plugin-path`. The default is `""` (string at 0x241c4). If the key is set, a `/` is
   appended.
2. `dlopen(snprintf("%s%s%s%s", path, "libwlxs-", name, ".so"), RTLD_LAZY)`. For `plugin = viv-output` this
   opens **`libwlxs-viv-output.so`** through the normal library search path.
3. `dlsym("wlxs_%s_plugin_info")`. In the name, every character that is not `isalnum` becomes `_`, which gives
   **`wlxs_viv_output_plugin_info`**.
   * If the symbol is missing, winston only warns (`"no %s found"`, log level 1) and **continues**. The info
     symbol is optional.
   * If present, winston runs `strncmp(info->version, "0.13.2 161130", 5)`, so only the prefix **`"0.13."`**
     must match. On a mismatch it logs `"%s: plugin version '%s' does not match '%s'"` and
     `"skipping plugin %s"`, then `dlclose`s the plugin.
   * If the config flag `show-help` is set, winston prints `"\n%s (%s) - %s\n"` (name, version, description)
     and `"   %s\n"` for each help line, then `dlclose`s the plugin without initialising it.
4. `dlsym("wlxs_" + name + "_plugin_init")`, where the first name character becomes `_` unless it is
   `isalpha`, and the rest follow the `isalnum` rule. This gives **`wlxs_viv_output_plugin_init`**. The
   fallback symbol is `wlxs_compositor_plugin_init`, with the warning
   `"Plugin %s (%s) does not implement the NEW init function name!"`.
5. `plugin = init(compositor, config)`.
   * If `plugin == NULL`, winston logs `"%s: failed to initialize plugin"`. **winston keeps running** with
     no outputs from this plugin.
   * Otherwise winston appends the plugin to `compositor->plugins` and sets
     `plugin->name = strdup(name)` and `plugin->dl_handle = handle` (offsets in §4.3).

The config used on the unit is `plugin = ivi, viv-output, xkb, screenshooter, notify`. ivi is loaded and
initialised **before** viv-output. **[C]** for the order of the list. That plugins are initialised in list
order is **[I]**.

### 1.2 Exported symbols of the original plugin (dynsym, **[C]**)

| symbol | type | notes |
|---|---|---|
| `wlxs_viv_output_plugin_info` | OBJECT, 12 bytes (.data 0x12cbc) | info struct, §1.3 |
| `wlxs_viv_output_plugin_init` | FUNC 0x4504 | init |
| `wlxs_fb_output_plugin_fini` | FUNC 0x5ed8 | generic fb-layer teardown (not called by winston directly) |
| `xs_output_control_interface`, `xs_output_interface` | OBJECT `wl_interface` | private protocol, §6.5. winston does not need them. |

### 1.3 `_plugin_info` (12 bytes) **[C]**

```c
struct wlxs_plugin_info {          // viv: .data 0x12cbc
    const char *version;           // +0x00 "0.13.2 161130"  (only first 5 chars checked)
    const char *description;       // +0x04 "output plugin using Vivante's 2D API"
    const char *const *help;       // +0x08 NULL-terminated list of help lines (for show-help)
};
// viv help lines: "fb = <fbdev-0>, <fbdev-1>, ...", "output-<N>-origin = <x>, <y>",
//                 "output-<N>-geometry = <phys_width>, <phys_height>", NULL
```

### 1.4 init / destroy

```c
struct wlxs_plugin *wlxs_viv_output_plugin_init(struct wlxs_compositor *c, struct wlxs_config *cfg);
```

* The return value is a pointer to an object that **starts with the generic plugin header** (§4.3), or
  NULL on failure. **[C]**
* `cfg` is opaque. Read it with winston's exports:
  * `int wlxs_config_get_string(cfg, key, const char **out)` returns 0 on success and -1 if the key is
    missing. **[C]**
  * `int wlxs_config_get_int(cfg, key, long *out)` returns 0 or -1. It uses `strtol(...,0)`, and the whole
    string must parse. **[C]**
  * `int wlxs_config_has_any(cfg, prefix)` returns 1 if any key starts with `prefix`. **[C]**
  * The config itself is a `wl_array` of `{char *key; char *value;}` pairs. **[C]**
* Teardown: at compositor shutdown winston walks `compositor->plugins`. For each plugin it calls
  `plugin->destroy(plugin)` (header +0x00, if non-NULL), then `dlclose(plugin->dl_handle)`, then
  `free(plugin->name)`. **[C]** (winston ~0xf7f0, decomp lines 2057-2085)
  * viv's destroy is `FUN_00012b1c`: `wlxs_fb_output_plugin_fini(p); free(p);`. **[C]**
  * The order is the `wl_list` order from `head.next`. Because loading uses `wl_list_insert(head, …)`
    (insert at the front), destroy runs in **reverse load order**. **[I]**

---

## 2. Output implementation table (`output->implementation`, at `wlxs_output +0x24`)

winston never calls the plugin except through this 0x54-byte table, plus the plugin header's `destroy`, plus
the `bind` callback passed to `wlxs_output_init` (§4.2). The member names come from winston assert strings
(`output->implementation->create_buffer`, `buffer->output->implementation->buffer_load`, …) and from the
names of the exported wrapper functions.

viv builds this table with `wcalloc(1, 0x54)` in `FUN_0001647c` (output setup). Unset slots are NULL.

### 2.1 Table layout

All functions are `extern "C"`. "NULL-ok" means winston checks the slot for NULL before calling it. Every
other slot is called unconditionally or asserted.

| off | member | C signature | viv impl | caller in winston (wrapper @addr) | NULL-ok |
|---|---|---|---|---|---|
| 0x00 | get_width | `int (struct wlxs_output *o)` returns the width in px (`vsi.xres`) | `FUN_000180c0` | `wlxs_output_get_width` @14af8 | no |
| 0x04 | get_height | `int (o)` returns `vsi.yres` | `FUN_00018100` | `wlxs_output_get_height` @14a70 | no |
| 0x08 | damage | `void (o, int x, int y, int w, int h)` with a rect in **global** coords | `FUN_00017674` → `FUN_00015d70` | `wlxs_output_damage` @149d8, from view damage `FUN_0001cf64` | no |
| 0x0c | trigger_update | `void (o)`: schedule a repaint | `FUN_000161b8` (`output_trigger_repaint`) | `wlxs_output_trigger_update` @14950, `wlxs_compositor_trigger_update`, `FUN_0001cf64` | no |
| 0x10 | set_background | `void (o, struct wlxs_buffer *b)` | `FUN_000176c0` | `wlxs_output_set_background` @148c8, **which has no callers (dead code)** | no (but never called) |
| 0x14 | create_buffer | `struct wlxs_buffer *(o, int w, int h, uint32_t format, int premultiplied)` | `FUN_00015058` | `wlxs_output_create_buffer` @15178, `wlxs_output_get_native_buffer` @1524c | no |
| 0x18 | wrap_buffer | `struct wlxs_buffer *(o, struct wl_resource *wl_buffer)` for a **non-shm** `wl_buffer` | `FUN_000139ec` (wraps a Vivante `wl_viv` buffer) | `wlxs_output_get_native_buffer` | asserted non-NULL when used |
| 0x1c | buffer_update | `void (struct wlxs_buffer *b)`: a non-shm buffer was re-attached | `FUN_0001251c` (no-op) | `wlxs_output_get_native_buffer` | asserted |
| 0x20 | buffer_load | `void (b, int dx, int dy, int sx, int sy, int w, int h, int src_stride, const void *src)` | `FUN_00013db0` | `wlxs_buffer_load` @147d4 | asserted |
| 0x24 | buffer_free | `void (b)`: destroy the buffer **including its memory** (see notes) | `FUN_00014258` | `wlxs_buffer_free` @14710 | asserted |
| 0x28 | buffer_width | `int (b)` | `FUN_00012b68` | `wlxs_buffer_width` @1464c | asserted |
| 0x2c | buffer_height | `int (b)` | `FUN_00012ba8` | `wlxs_buffer_height` @14584 | asserted |
| 0x30 | buffer_get_pixel | `uint32_t (b, int x, int y)`: ARGB8888 pixel | `FUN_00013748` | `wlxs_buffer_get_pixel` @144c0 | asserted |
| 0x34 | buffer_has_alpha | `int (b)` | `FUN_00012e38` | `wlxs_buffer_has_alpha` @143fc | asserted |
| 0x38 | buffer_read_pixels | `void (b, int x, int y, int w, int h, int dst_stride, void *dst)` | `FUN_00014988` | `wlxs_buffer_read_pixels` @14318 | asserted |
| 0x3c | set_hw_cursor | unknown, NULL in viv | — | `FUN_00014278` (`wlxs_output_set_hw_cursor`), no callers | yes |
| 0x40 | move_hw_cursor | unknown, NULL in viv | — | `FUN_000141d4` (`wlxs_output_move_hw_cursor`), no callers | yes |
| 0x44 | destroy_hw_cursor | unknown, NULL in viv | — | `FUN_00014144` (`wlxs_output_destroy_hw_cursor`), no callers | yes |
| 0x48 | screenshot | `void (o, struct wl_resource *shm_wl_buffer)` | `FUN_000177c4` | `wlxs_output_screenshot` @14d08 (screenshooter plugin) | yes (falls back to 0x4c) |
| 0x4c | read_pixels | `void (o, int x, int y, int w, int h, int stride, void *dst)` | `FUN_00017740` | `wlxs_output_read_pixels` @14c34 (ivi snapshot), and the screenshot fallback | yes (logs "output plugin lacks read_pixels functionality") |
| 0x50 | update_pending | `int (o)` returns non-zero if a repaint is scheduled or pending | `FUN_00016164` | `wlxs_output_update_pending` @14b80 (ivi) | yes (logs "lacks update_pending", returns 0) |

Confidence:

* **[C]** offsets, the viv function at each offset (slot address computed from the literal pool, e.g.
  `ops[0] = GOT 0x22a88 + 0xffff5638 = 0x180c0`), wrapper addresses, and the NULL checks.
* **[C]** signatures for 0x00-0x38, 0x48, 0x4c and 0x50, derived from the arguments that callers and callees
  actually use. The winston wrappers are register pass-through tail calls.
* **[C]** that slots 0x3c, 0x40 and 0x44 exist and are optional, and their names. **[U]** their signatures:
  only `o` is visibly passed, and nothing calls them.

### 2.2 Semantics per member (what a replacement must do)

**get_width / get_height.** Return the output size in pixels.

* Constraint: these are called from `wlxs_output_init`, so `implementation` must be set **before**
  `wlxs_output_init`. **[C]**

**damage(o, x, y, w, h).** Accumulate damage, in global compositor coordinates.

* viv clips the rect against the output rect (origin `o->x,o->y`, size xres×yres) with `wlxs_rect_intersect`,
  then `wlxs_region_union_rect`s it into **both** per-page damage regions (+0x130 and +0x13c, see §5).
* winston always follows a damage call with `trigger_update`. **[C]** (`FUN_0001cf64`)

**trigger_update(o).** Make sure a repaint happens soon. viv's repaint state machine:

* state IDLE (0): add a `wl_event_loop_add_idle(loop, fb_output_repaint, o)` and set the state to
  SCHEDULED (1).
* state WAITFORVSYNC (2): set the state to PENDING (3).
* otherwise: do nothing. **[C]** (`FUN_000161b8`)

**create_buffer(o, w, h, format, premul).** Allocate an *empty* compositor-side image and return a pointer
to a struct that **begins with the 0x18-byte `wlxs_buffer` header** (§4.4).

* The header must be zeroed. viv uses `calloc(1, 0x34)`. winston calls
  `wlxs_buffer_init(b, resource_or_NULL, o)` on the result, and that function fills the header.
* `format` is a **`wl_shm_format`** value:
  * `0` (ARGB8888) → viv picks `gcvSURF_A8R8G8B8` (0xd4), a buffer with alpha.
  * **any other value** → `gcvSURF_X8R8G8B8` (0xd3), no alpha. **[C]** (`FUN_00015058`)
* `premul`:
  * `1` → viv sets color type `gcvSURF_COLOR_ALPHA_PRE` (2): pixels are premultiplied.
  * `0` → `gcvSURF_COLOR_LINEAR` (1): straight alpha. **[C]** for the flag mapping. **[I]** for the meaning.
* Callers and their arguments:
  * for every new client `wl_shm` buffer (`wlxs_output_get_native_buffer`):
    `create(o, shm_w, shm_h, wl_shm_buffer_get_format(), 1)` **[C]**
  * for compositor images (pointer/cursor images, `FUN_000108cc`): `(o, w, h, 0, 0)` **[C]**
  * inside the plugin: the shadow buffer `(o, xres, yres, 1, 0)`, the background image `(o, w, h, 0, 0)`,
    and the fb-content background `(o, xres, yres, 1, 0)` **[C]**
* winston calls `wl_display_init_shm` and never adds formats. Clients can therefore only use ARGB8888 and
  XRGB8888 shm buffers. **[C]** (imports)
* Every buffer is 32 bpp.

**wrap_buffer(o, wl_buffer).** Called only for **non-shm** `wl_buffer`s, i.e. Vivante EGL `wl_viv` buffers.

* viv `FUN_000139ec` asserts `!wl_shm_buffer_get(resource)` and takes the `gcoSURF` from the `wl_viv`
  resource's user data (`[1]`, or `[0xd]` for the "new buffer version"). **[C]**
* A software plugin cannot read those. **Return NULL.**
  * winston then calls `wl_resource_post_no_memory` on the surface (winston ~0x1bc1c). The client gets an
    error, but the compositor survives. **[C]** (decomp line 10192-10196)
* Do **not** leave this slot NULL: winston asserts on it (`output->implementation->wrap_buffer`, line 0xf4)
  as soon as a non-shm buffer is attached. **[C]**

**buffer_update(b).** Called when a known non-shm buffer is re-attached. Make it a no-op. **[C]**

**buffer_load(b, dx, dy, sx, sy, w, h, stride, src).** Copy a `w×h` block of 32-bit pixels from
`src + sy*stride + sx*4` to the buffer at (dx, dy).

* viv asserts `buffer->height >= dy + h` and `buffer->stride >= (dx + w) * 4`, then copies with `memcpy`
  row by row. **[C]** (`FUN_00013db0`)
* Caller: winston surface commit `FUN_0001ae48`. For each rect of the surface's pending damage, clipped to
  the surface size, it calls `wlxs_buffer_load(buf, x, y, x, y, w, h, shm_stride, shm_data)`.
  Damage is therefore *copied* into the plugin's buffer at commit time. **[C]**

**buffer_free(b).** Release all plugin resources of `b`.

* Callers:
  * `wlxs_buffer_unref`, when `ref_count` drops to 0 and the buffer has no resource **[C]**
  * the `wl_buffer` destroy listener `FUN_00015648`, when `ref_count == 0` **[C]**
  * the plugin itself, at teardown **[C]**
* winston never touches `b` afterwards. A replacement should `free()` the struct here.
* viv only destroys the GPU surface and **leaks the 0x34-byte struct**. **[C]** (disassembly 0x14258-0x142dc
  has no `free`)

**buffer_width / buffer_height.** Return the size in pixels.

**buffer_get_pixel(b, x, y).** Return the ARGB8888 value; winston compares `pixel >> 24` with the surface's
alpha-picking threshold (surface +0xe0) in `FUN_0000d86c` (input picking). **[C]**

* winston guarantees `0 <= x < surface_w` and `0 <= y < surface_h`.
* viv's decompiled body locks and unlocks the surface and returns the constant `0xff000000`. Ghidra removed
  "unreachable" blocks, so the real body is **[U]**.
* A software plugin should return the real pixel. For XRGB buffers it should force alpha to 0xff.

**buffer_has_alpha(b).** Return 1 if the buffer format has an alpha channel (ARGB), 0 for XRGB.

* viv tests the alpha component descriptor of the gc format. **[C]**
* Used by winston for opaque-region and input decisions (decomp lines 9324, 10109, 10252).

**buffer_read_pixels(b, x, y, w, h, stride, dst).** Copy `w×h` pixels starting at (x, y) to `dst` as
X8R8G8B8.

* viv ignores `stride` and assumes `w*4`. **[C]** (`FUN_00014988`)
* A replacement should honour `stride`.

**screenshot(o, wl_buffer).** If `wl_shm_buffer_get(res)` is NULL, log
`"only shm buffers are supported as screenshooter target"`. Otherwise:

* viv reads the **front** page: `y0 = (double_buffered && vsi.yoffset != 0) ? yres : 0`, then calls
  `wlxs_buffer_read_pixels(fb_wrapper, 0, y0, shm_w, shm_h, shm_stride, shm_data)`. **[C]** (`FUN_000177c4`)

**read_pixels(o, x, y, w, h, stride, dst).** viv **ignores x and y** and reads the front page from (0, y0)
exactly like screenshot. **[C]** (disassembly 0x17740)

* Caller: ivi `output_make_snapshot` (ivi `FUN_00014474`). If `update_pending(o)` is false it reads
  immediately. Otherwise it registers a listener on `compositor->frame_signal` (+0x3c) and reads at the
  next `wlxs_compositor_frame_update(compositor, o)`. **[C]**

**update_pending(o).** Return `state == SCHEDULED || state == PENDING`. **[C]** (`FUN_00016164`)

### 2.3 viv's private blitter vtable (`output +0x168`, .data 0x12c68, 0x54 bytes)

This vtable is reference only: a replacement can structure its internals any way it likes. It defines the
exact blend and copy semantics. The generic fb layer (`wlxs-fb-output.c`) calls it like this.
**[C]** for the offsets, which come from the .data relocation dump, and for the call sites.

| off | name (from assert strings) | signature | called by |
|---|---|---|---|
| 0x00 | fb_output_blit_set_dst | `(o, wlxs_buffer *dst)` | repaint |
| 0x04 | fb_output_blit_set_src | `(o, wlxs_buffer *src, int alpha)` | repaint, background, view draw (`FUN_00015280` wrapper) |
| 0x08 | fb_output_blit | `(o, int dx, int dy, int sx, int sy, int w, int h)`: 1:1 blit using the current src, dst and blend state | `FUN_00015294`, background, single-buffer copy |
| 0x0c | fb_output_finish | `(o)`: wait for the GPU (`gcoHAL_Commit(stall)`) and unlock src and dst | after `wlxs_output_repaint` |
| 0x10 | wait_vsync | `(o, struct fb *fb)`: `ioctl(fb->fd, FBIO_WAITFORVSYNC=0x40044620, 0)` | vsync worker thread |
| 0x14 | fb_output_flush | `(o)` (`gco2D_Flush`) | single-buffer path after the shadow→fb copy |
| 0x18 | fb_output_wrap_framebuffer | `wlxs_buffer *(o, struct fb *fb)`: a buffer over the whole mmapped fb (xres_virtual × yres_virtual, line_length) | output setup |
| 0x1c-0x40 | create_buffer … buffer_read_pixels | same as implementation slots 0x14-0x38, copied 1:1 | — |
| 0x44 | fb_output_stretchblit | `(o, cx, cy, cw, ch, dx, dy, dw, dh, sx, sy, sw, sh)`: scale src rect to dst rect and write only the clip rect. 13 args, all int | view draw (transformed views) |
| 0x48 | output_buffer_copy | `(o, dx, dy, sx, sy, w, h)`: copy without blending | **never called** (no reference in the fb layer) |
| 0x4c | (custom view draw) | `(o, view, x, y, w, h, surface)` | view draw, if non-NULL. NULL in viv |
| 0x50 | (begin repaint) | `(o)` | start of repaint, if non-NULL. NULL in viv |

**Blend semantics of `set_src(o, b, alpha)`** (`FUN_00014ba4`, **[C]** for the GC calls, **[I]** for the
mapping of Vivante enums to math). Here `A` = the buffer has an alpha channel, `P` = the buffer is
premultiplied (`premul` flag at create).

| alpha | A | operation |
|---|---|---|
| `< 0` (passed as `-1`/`0xffffffff`) | any | **plain copy** (`gco2D_DisableAlphaBlend`, or blend ONE/ZERO) |
| `== 255` | no | plain copy (blend ONE/ZERO) |
| `0..254`, or `255` with A | — | `dst = S + dst·(1 − Sa)` (blend factors ONE / INV_SRC_ALPHA). The source is premultiplied first if not P, then scaled by `alpha/255`. If A: `Sa = Apix·alpha/255` (global-alpha SCALE). If not A: `Sa = alpha/255` (global alpha replaces pixel alpha). |

Stretch (0x44) uses `gco2D_FilterBlitEx2` (filtered scaling). Its source rect is inset by half the integer
scale factor (`sw/dw`, `sh/dh`). Nearest or bilinear is an acceptable software approximation.

---

## 3. The blit model: how a repaint draws

### 3.1 Repaint (`fb_output_repaint` = `FUN_00015418`, idle callback; **[C]**)

```
repaint(o):                                   // runs as wl_event_loop idle, state == SCHEDULED
  wlxs_compositor_frame_update(o->compositor, o)
  assert(o->repaint_state == SCHEDULED)
  D = *o->damage_current                      // region ptr at +0x12c (see §5)
  if region_empty(D):
      post_frames(o); trigger_vsync(o); return
  [impl+0x50](o) if set
  back_yoff = (vsi.yres_virtual >= 2*yres && vsi.yoffset == 0) ? yres : 0
  set_dst(o, single_buffered ? shadow(+0x15c) : fb_wrapper(+0x158))
  if background(+0x150):                       // tile background over (D ∩ o->region)
      set_src(o, bg, -1)
      for r in rects(D ∩ o->region):
        for each bw×bh tile (tx,ty) of a grid anchored at GLOBAL (0,0) that r touches:
          s = r ∩ tile
          blit(o, s.x1-o->x, s.y1-o->y+back_yoff, s.x1-tx*bw, s.y1-ty*bh, s.w, s.h)
  wlxs_output_repaint(o, draw_view)            // winston walks the views, calls draw_view (§3.2)
  impl->finish(o)
  wlxs_output_post_frames(o)                   // frame callbacks of surfaces on this output
  if single_buffered (yres_virtual < 2*yres):
      trigger_vsync(o)                         // worker waits for vsync concurrently
      set_dst(o, fb_wrapper); set_src(o, shadow, 0xff)
      for r in rects(D): blit(o, r.x1-o->x, r.y1-o->y, same, same, r.w, r.h)
      region_clear(D); impl->flush(o)
  else:
      vsi.yoffset = vsi.yoffset ? 0 : yres; vsi.activate |= FB_ACTIVATE_VBL(0x10)
      ioctl(fd, FBIOPAN_DISPLAY=0x4606, &vsi)  // perror("FBIOPAN_DISPLAY") on failure
      region_clear(D)
      o->damage_current = vsi.yoffset ? &o->damage[0](+0x130) : &o->damage[1](+0x13c)
      trigger_vsync(o)
```

### 3.2 What winston's `wlxs_output_repaint(o, cb)` does (winston 0x15460, **[C]**)

* For each view `v` in `compositor->views` (list head at compositor +0x20, link at `view+0xc`, iterated from
  `head.next` = bottom-most first): if `view->visible_region` (+0x104) is non-empty, it walks the surface
  tree with `FUN_00013fe0(ctx, 0, 0, v->surface)`:
  * The node's subsurface array (`surface+0x08`, a `wl_array` of `struct sub*`) is walked in order. A NULL
    entry means "the parent itself goes here". Each non-NULL entry `{int x; int y; ?; surface *s}` recurses
    with an accumulated offset.
  * A surface is drawn only if it has a buffer (`surface+0x28 != NULL`) and `(1 << o->id) & surface->output_mask(+0xe4)`.
  * Drawing means `cb(o, v, x, y, s)`, with `(x, y)` the integer offset of the subsurface relative to the
    view's surface.
* Then, for each `v` in `compositor->cursor_views` (+0x28, link `view+0xc`), it calls
  `cb(o, v, 0, 0, v->surface)` with no mask or subsurface handling.

**`cb` signature:** `void draw_view(struct wlxs_output *o, struct wlxs_view *v, int x, int y, struct wlxs_surface *s);`

### 3.3 `draw_view` (`FUN_000178a8`), which a replacement must re-implement (**[C]**)

All view geometry is 24.8 fixed point. Notation: `trunc(v) = v/256` with C truncation, `floor`, `ceil`, and
`round(v) = (v>0 ? v+128 : v-127)/256` (C truncation), as used by viv.

```
draw_view(o, v, x, y, s):
  if v->alpha(+0xf0) == 0: return
  X = x*256; Y = y*256
  if v->transformed(+0x34):
     if impl[0x4c]: custom path (viv: absent)
     elif have_stretch(impl[0x44]): TRANSFORMED PATH (below); return
  // ---- plain path (also the fallback for transformed views if no stretch) ----
  px = X + v->vtx[0].x(+0x38);  py = Y + v->vtx[0].y(+0x3c)        // top-left, 24.8
  left = trunc(px); top = trunc(py)
  sxc = ceil(v->src_x(+0x24)); syc = ceil(v->src_y(+0x28))
  if s == v->surface:
     w = min_u(floor(wlxs_view_get_src_width(v)),  s->width(+0x20)  - sxc)
     h = min_u(floor(wlxs_view_get_src_height(v)), s->height(+0x24) - syc)
  else:  w = s->width - sxc;  h = s->height - syc
  R = rect(left, top, left+w, top+h) ∩ *o->damage_current ∩ v->visible_region(+0x104)
  if empty(R): return
  ox = trunc(px - v->src_x);  oy = trunc(py - v->src_y)       // global→buffer offset
  if v->alpha == 255:
     O = v->opaque_region(+0xf8) ∩ R            // global coords
     if !empty(O): set_src(o, s->buffer, -1); blit_region(O)
     R -= O
  if !empty(R): set_src(o, s->buffer, v->alpha); blit_region(R)

blit_region(Q):   back_yoff as in §3.1
  for r in rects(Q):
     blit(o, r.x1 - o->x, r.y1 - o->y + back_yoff, r.x1 - ox, r.y1 - oy, r.x2-r.x1, r.y2-r.y1)
```

The transformed path (scale and translate only: the bounding box of two transformed corners) works like
this:

* Source rect `(sx, sy, sw, sh)`, in buffer pixels:
  * if `v->has_src_rect(+0x20)`: `[X..X+s->w·256] × [Y..]` clipped to `src_x..src_x+src_w` (+0x24/+0x2c) and
    `src_y..src_y+src_h` (+0x28/+0x30), then rounded
  * otherwise: `(0, 0, s->width, s->height)`
* `wlxs_view_transform_to_global(v, &x0, &y0)` and `(v, &x1, &y1)` give the destination
  `dst = round(x0, y0, x1-x0, y1-y0)`.
* `R = dst ∩ damage ∩ visible_region`.
* Call `set_src(o, s->buffer, alpha)` once. Then, for each rect r of R:
  `stretchblit(o, r.x1-o->x, r.y1-o->y+back_yoff, r.w, r.h, dst.x-o->x, dst.y-o->y+back_yoff, dst.w, dst.h, sx, sy, sw, sh)`.
* Rotation is not supported by viv. **[C]**

### 3.4 Coordinate spaces

* **Global**: damage, view vertices, view regions, the output origin `(o->x, o->y)` and `o->region` (+0x30).
* **Output/page**: `dx = gx - o->x` and `dy = gy - o->y + back_yoff`, which indexes into the fbdev virtual
  buffer, or into the shadow buffer with `back_yoff = 0`.
* **Buffer**: `sx = gx - ox`. Buffers are top-left origin and 32 bpp ARGB/XRGB in little-endian `u32`
  (`0xAARRGGBB`).
* There is no output transform (rotation or flip) anywhere. The output scale is always 1. **[C]**

---

## 4. Struct layouts

### 4.1 compositor: fields relevant to an output plugin

| off | field | conf. | used by |
|---|---|---|---|
| 0x00 | `struct wl_display *display` | C | plugin init (`*compositor`), frame_update idle |
| 0x10 | `wl_list outputs` (link = `output+0x00`) | C | `FUN_0000f9a4` (add, appended at the tail), `get_output`, `trigger_update` |
| 0x20 | `wl_list views` (link = `view+0x0c`), bottom→top | C | `wlxs_output_repaint` |
| 0x28 | `wl_list cursor_views` (link = `view+0x0c`) | C | `wlxs_output_repaint` |
| 0x34 | `wl_list plugins` (link = `plugin+0x08`) | C | loader, teardown |
| 0x3c | `wl_signal frame_signal`: emitted as `notify(listener, output)` at each frame_update | C | `wlxs_compositor_frame_update`, ivi |
| 0xbc | `uint8 views_dirty` | C | frame_update |

### 4.2 `struct wlxs_output` base (0x3c bytes; the plugin embeds it at offset 0 of its per-output object)

`wlxs_output_init(o, compositor, bind_cb)` (winston 0x14ec0) **[C]**:

* stores `+0x18 = bind_cb`, `+0x2c = compositor`, `+0x10 = compositor->display`
* `+0x14 = wl_global_create(display, &wl_output_interface, 2, o, bind)`
* `wl_list_init(+0x00)` and `wl_list_init(+0x08)`; `wlxs_region_init(+0x30)`
* appends `o` to `compositor->outputs` (`FUN_0000f9a4`, which also recomputes input-group bounds using
  get_width/get_height)
* `wlxs_region_union(+0x30, o->x, o->y, get_width(o), get_height(o))`
* returns `global != NULL`

The plugin must set `+0x1c`, `+0x20`, `+0x24` and `+0x28` **before** calling it. `wlxs_output_fini(o)`
destroys the global, finalises the region and removes the output from the lists. It does not free.

| off | field | set by | conf. |
|---|---|---|---|
| 0x00 | `wl_list link` (in compositor->outputs) | winston | C |
| 0x08 | `wl_list resource_list` (bound `wl_output` resources) | winston | C |
| 0x10 | `struct wl_display *display` | winston | C |
| 0x14 | `struct wl_global *global` (wl_output v2) | winston | C |
| 0x18 | `void (*bind_cb)(struct wl_resource *wl_output_res)` | init arg | C |
| 0x1c | `int32 x` (global origin) | plugin | C |
| 0x20 | `int32 y` | plugin | C |
| 0x24 | `const struct wlxs_output_impl *implementation` (§2) | plugin | C |
| 0x28 | `uint32 id`: output index, used for `1<<id` masks and `wlxs_compositor_get_output` | plugin | C |
| 0x2c | `struct wlxs_compositor *compositor` | winston | C |
| 0x30 | `wlxs_region region` (the output rect, global coords) | winston | C |

**bind_cb.** winston's bind handler `FUN_0001501c` creates the `wl_output` resource with
`version = min(client, 2)` and user data `o`, inserts it into `+0x08`, calls `bind_cb(resource)`, and then
sends `done` (event 2) if the version is at least 2. viv's `bind_cb` is `FUN_00016038`, which sends:

* `geometry(o->x, o->y, phys_w_mm, phys_h_mm, subpixel=0, "unknown", "unknown", transform=0)`
* `mode(flags=3 (current|preferred), xres, yres, refresh_mHz)`, where
  `refresh_mHz = (1e5/htotal)·(1e5/vtotal)·(1e5/pixclock)`, with `htotal = xres + left + right + hsync_len`
  and `vtotal` built the same way from the vertical timings in `vsi`. **[C]**

Fields beyond 0x3c are private to the plugin. Neither winston nor ivi reads them: no winston or ivi access
above +0x30 was found, and ivi uses only +0x28 and +0x2c. **[I]**

### 4.3 Plugin object

| off | field | conf. |
|---|---|---|
| 0x00 | `void (*destroy)(struct wlxs_plugin *)`: called by winston at shutdown | C |
| 0x04 | `char *name`: **written by winston** (strdup) after init | C |
| 0x08 | `wl_list link`: written by winston (compositor->plugins) | C |
| 0x10 | `void *dl_handle`: written by winston | C |

The generic header is 0x14 bytes. ivi has the same header (`calloc(1, 0x48)`, `+0 = destroy`). The rest is
private. viv's 0x40-byte object continues like this:

| off | field | conf. |
|---|---|---|
| 0x14 | `struct vsync_worker *workers` (n × 0x24) | C |
| 0x18 | `struct fb_output *outputs` (n × 0x170, one calloc'd array) | C |
| 0x1c | `uint32 num_outputs`, set at the **end** of init | C |
| 0x20 / 0x24 | pipe read fd / write fd (vsync workers → main loop) | C |
| 0x28 | `wl_event_source *` for the pipe | C |
| 0x2c | `wlxs_buffer *background` (from the config `background` image, shared by all outputs) | C |
| 0x30 | `wl_global *xs_output_control` | C |
| 0x34 | gco2D engine (viv) | C |
| 0x38 / 0x3c | current src / dst buffer (viv blitter state) | C |

### 4.4 `struct wlxs_buffer` header (0x18 bytes; the plugin's buffer struct must start with it)

| off | field | conf. |
|---|---|---|
| 0x00 | `struct wl_listener destroy_listener` (link 8 bytes; `notify` at +0x08 = winston `FUN_00015648`) | C |
| 0x0c | `struct wl_resource *resource` (the client `wl_buffer`, or NULL) | C |
| 0x10 | `struct wlxs_output *output` (used to find `implementation`) | C |
| 0x14 | `int32 ref_count` | C |

* `wlxs_buffer_init(b, res, o)` sets `+0x10 = o`, `+0x14 = 0`, `+0x0c = res`. If `res` is non-NULL it also
  sets `notify` and calls `wl_resource_add_destroy_listener(res, b)`. **[C]**
* `wlxs_buffer_get(res)` = `wl_resource_get_destroy_listener(res, notify)`, i.e. the reverse lookup. **[C]**
* `wlxs_buffer_ref` and `wlxs_buffer_unref` change `ref_count`. When it reaches 0:
  * with a resource: send `wl_buffer.release`
  * without a resource: call `buffer_free`. **[C]**
* When the resource is destroyed: if `ref_count == 0` call `buffer_free`, otherwise set `resource = NULL`.
  **[C]**

viv's private part, total 0x34 bytes **[C]**: +0x18 `gcoSURF`, +0x1c physical address, +0x20 locked flag,
+0x24 width, +0x28 height, +0x2c stride, +0x30 gc format.

**How client shm buffers are wrapped** (`wlxs_output_get_native_buffer` = `FUN_0001524c`, **[C]**):

* If `wlxs_buffer_get(res)` finds an existing buffer:
  * shm: nothing more to do
  * non-shm: assert `b->output == o`, then call `buffer_update(b)`
* Otherwise:
  * shm: `create_buffer(o, shm_w, shm_h, shm_format, 1)`
  * non-shm: `wrap_buffer(o, res)`
  * In both cases, then call `wlxs_buffer_init(b, res, o)`.
* Pixels are then pushed by `buffer_load` per damage rect at commit (§2.2).
* For each committed buffer, winston stores the buffer, its width and its height in surface fields +0x28,
  +0x20 and +0x24 (decomp ~line 9660).

### 4.5 Views and surfaces (read by `draw_view` only)

`wlxs_view` **[C]** unless noted:

| off | field |
|---|---|
| 0x00 | `wlxs_surface *surface` |
| 0x0c | `wl_list link` (compositor->views / cursor_views) |
| 0x20 | `int has_src_rect` |
| 0x24, 0x28 | src_x, src_y (24.8) |
| 0x2c, 0x30 | src_w, src_h (24.8; read through `wlxs_view_get_src_width`/`height`) |
| 0x34 | `int transformed` (vertex mode, `wlxs_view_setup_transform`) |
| 0x38..0x54 | 4 vertices `{x, y}` (24.8, global): TL, TR, BL, BR. `vtx[0]` is the position |
| 0x58 | dirty flags |
| 0x60 | transform matrix (use `wlxs_view_transform_to_global`) |
| 0xf0 | `uint32 alpha` 0..255 |
| 0xf8 | `wlxs_region opaque_region` (global) |
| 0x104 | `wlxs_region visible_region` (global; computed in `wlxs_compositor_frame_update` → `FUN_0000ec9c`) |

`wlxs_surface` **[C]**:

| off | field |
|---|---|
| 0x08 | `wl_array subsurfaces` (entries `struct { int x, y, ?; wlxs_surface *s; } *`; NULL = parent) |
| 0x20, 0x24 | width, height (of the attached buffer) |
| 0x28 | `wlxs_buffer *buffer` |
| 0xe0 | alpha-picking threshold |
| 0xe4 | `uint32 output_mask` (`1<<output.id`) |
| 0xe8 | output id whose repaint posts this surface's frame callbacks |

### 4.6 Regions and rects (winston exports; the plugin may use them directly)

* `wlxs_region` = a `wl_array` of `struct wlxs_rect { int32 x1, y1, x2, y2; }`, 16 bytes per rect.
  * `wlxs_region_rectangles(r, int *n)` returns `data` and sets `n = size >> 4`.
  * `wlxs_region_empty(r)` is `size == 0`. `wlxs_region_clear(r)` sets `size = 0`. **[C]**
* Exports used by viv:
  * `wlxs_region_init`, `_fini`, `_copy(dst, src)`
  * `_copy_intersection(dst, const wlxs_rect *, src_region)`, `_intersect_region(dst, other)`
  * `_subtract_region(dst, other)`, `_union_rect(r, const wlxs_rect *)`, `_clear`, `_empty`, `_rectangles`
  * `int wlxs_rect_intersect(wlxs_rect *r, x, y, w, h)` (in place; returns non-empty)
* Other helpers:
  * `wlxs_log(int level, fmt, ...)`. Levels: 0 error, 1 warning, 2 info, 3 debug. **[I]**
  * `wcalloc_real(n, size, file, line)`
  * `wlxs_load_image(path, int *w, int *h, int *stride)`, which returns malloc'd 32-bit pixels **[C]**.
    Whether it premultiplies is **[U]**.

### 4.7 viv per-output object (0x170 bytes; private, shown for reference)

| off | field | conf. |
|---|---|---|
| 0x000 | `wlxs_output base` (0x3c) | C |
| 0x03c | `struct fb_fix_screeninfo fsi` (0x44) — `struct fb` starts here | C |
| 0x080 | `struct fb_var_screeninfo vsi` (0xa0) | C |
| 0x120 | `int fd` | C |
| 0x124 | `void *mem` (mmap of smem_len) | C |
| 0x128 | ? (not touched, but zeroed by teardown memset 0x3c..0x127) | U |
| 0x12c | `wlxs_region *damage_current` (→ 0x130 or 0x13c) | C |
| 0x130 | `wlxs_region damage[0]` (page 0) | C |
| 0x13c | `wlxs_region damage[1]` (page 1) | C |
| 0x148 / 0x14c | physical width / height in mm | C |
| 0x150 | `wlxs_buffer *background` (drawn) | C |
| 0x154 | `wlxs_buffer *own_background` (freed by the output) | C |
| 0x158 | `wlxs_buffer *fb` (wraps the whole virtual fb) | C |
| 0x15c | `wlxs_buffer *shadow` (only when single-buffered) | C |
| 0x160 | `int repaint_state` (0 IDLE, 1 SCHEDULED, 2 WAITFORVSYNC, 3 PENDING; names from asserts) | C |
| 0x164 | `struct plugin *plugin` | C |
| 0x168 | `const struct viv_impl *impl` (§2.3) | C |
| 0x16c | `uint32 vsync_interval` (vsyncs per frame; default 1) | C |

The `struct fb` passed to impl `wait_vsync` and `wrap_framebuffer` is `&output->fsi`: fsi, vsi, fd, mem.

---

## 5. Frame and vsync model

**viv's design** (**[C]**: `FUN_00016d20`, `FUN_00015af4`, `FUN_00015bdc`, `FUN_00015358`, `FUN_000162a8`):

* One `pipe()` per plugin. The read end is registered with
  `wl_event_loop_add_fd(loop, rfd, WL_EVENT_READABLE, vsync_worker_sync_done, plugin)`.
* One **pthread per output**. Its worker struct is 0x24 bytes:
  `{ output*, id, pthread_t, bool quit (+0xc), pthread_barrier_t (+0x10, count 2) }`.
* Worker loop:
  ```
  loop {
      barrier_wait
      if quit: exit
      repeat o->vsync_interval times: impl->wait_vsync(o, &o->fb)   // ioctl FBIO_WAITFORVSYNC
      write(pipe_w, &id, 4)
  }
  ```
* `trigger_vsync(o)` (main thread): asserts `id < num_outputs`, sets `state = WAITFORVSYNC`, then waits on
  the barrier, which releases the worker.
* `sync_done` (main loop) reads an id and asserts the state is WAITFORVSYNC or PENDING:
  * if PENDING: `state = IDLE` and `trigger_repaint(o)`, which schedules the next idle repaint
  * otherwise: `state = IDLE`
* State flow:
  * `trigger_update`: IDLE → SCHEDULED (idle callback), or WAITFORVSYNC → PENDING
  * repaint: SCHEDULED → WAITFORVSYNC
  * vsync done: back to IDLE, or a new repaint
* `wlxs_compositor_frame_update(compositor, o)` must be called **at the start of every repaint**. It does
  three things:
  * emits `compositor->frame_signal` (ivi snapshots)
  * **recomputes view transforms and visible/opaque regions** (`FUN_0000ec9c`). Without this call
    `visible_region` stays stale and nothing is drawn.
  * schedules an idle `wl_display_flush_clients` **[I]** (`0xd864` tail-calls a PLT stub with
    `compositor->display`)
* `wlxs_output_post_frames(o)` sends the frame-done callbacks of every surface whose frame output is `o->id`,
  walking the views and subsurfaces. viv calls it once per repaint, **after drawing and before the
  flip/vsync**, including when the damage was empty.
* At teardown, `wlxs_fb_output_plugin_fini` sets `quit`, waits on the barrier and joins each worker. It then
  removes the pipe source, closes both fds, frees the arrays and destroys the `xs_output_control` global.

**Minimal software model (no threads needed).** The thread exists only because `FBIO_WAITFORVSYNC`
blocks. A correct replacement can:

* keep the same 4-state machine
* on repaint: `frame_update` → draw → `post_frames` → present → `state = WAITFORVSYNC` → arm a
  `wl_event_loop_add_timer` (or `wl_event_source_timer_update`) for `vsync_interval × 16 ms`
* on the timer: `if state == PENDING { state = IDLE; trigger_update(o) } else { state = IDLE }`
* report `update_pending` exactly as `state ∈ {SCHEDULED, PENDING}`

Both functions are exported by the bundled `libwayland-server.so.0` **[C]**. Without throttling, clients that
redraw on every frame callback would spin the CPU. If real vsync is wanted, keep one thread per output that
does `ioctl(FBIO_WAITFORVSYNC)` and writes to a pipe, as viv does.

---

## 6. fbdev usage and config

### 6.1 Output setup per fbdev (`FUN_0001647c`, **[C]**, in order)

1. `fd = open(path, O_RDWR)`. On failure log `"unable to open %s: %m"` and `"failed to setup fb %s"`.
2. `FBIOGET_VSCREENINFO` (0x4600) into `vsi`, then `vsi.activate |= FB_ACTIVATE_VBL` (0x10).
3. If `yres_virtual < 2*yres`:
   * set `yres_virtual = 2*yres` and `xoffset = 0`
   * call `FBIOPUT_VSCREENINFO` (0x4601) and then `GET` again
   * **if PUT returns < 0, setup fails**. If the driver accepts but clamps `yres_virtual`, the output runs
     single-buffered with a shadow buffer.
4. `FBIOBLANK` (0x4611) with arg 0 (`FB_BLANK_UNBLANK`). Errors are only `perror`ed.
5. `FBIOGET_FSCREENINFO` (0x4602) into `fsi`. Failure means setup fails.
6. `mem = mmap(NULL, fsi.smem_len, PROT_READ|PROT_WRITE, MAP_SHARED, fd, 0)`.
7. Create the implementation table. Set `impl`, `id = N`, origin `x,y` (§6.3), `vsync_interval`, and the
   physical size.
8. Initialise the damage regions. `damage_current = vsi.yoffset ? &damage[0] : &damage[1]`.
9. `fb = impl->wrap_framebuffer(o, &fb)`, then `wlxs_buffer_init(fb, NULL, o)`.
10. `wlxs_output_init(o, compositor, bind_cb)`.
11. If single-buffered: `shadow = wlxs_output_create_buffer(o, xres, yres, 1, 0)`.
12. Background, decided in this order:
    * Use the plugin-wide image from the config key `background` (`wlxs_load_image`, then
      `create_buffer(..., 0, 0)` and `buffer_load`).
    * If there is none, **snapshot the current fb content**: `create_buffer(o, xres, yres, 1, 0)`, then
      `buffer_load(..., stride = fsi.line_length, src = mem)`. This reads page 0 as 32-bit pixels, so the
      boot splash stays visible behind the clients. **[C]**
13. `damage(o, o->x, o->y, xres, yres)` and `trigger_update(o)`. The idle repaint runs once the plugin
    init has returned.

### 6.2 Pixel formats (`fb_output_wrap_framebuffer` = `FUN_00014680`, **[C]** for the fields tested)

viv maps `(bits_per_pixel, green.length, blue.offset)` to a gc format:

* 16 bpp: `green.length` 5 → a table indexed by `blue.offset-1`; 6 with `blue.offset == 11` → RGB565 /
  BGR565; 4 with `blue.offset == 12` → ARGB4444 variants
* 24 bpp: `blue.offset == 0` → one format, else another
* 32 bpp and others: a table indexed by `blue.offset - 8`, with a fallback

The frame buffer wrapper spans `xres_virtual × yres_virtual` with `fsi.line_length` and `smem_start` as its
physical address. A software plugin needs at least these two formats:

* **XRGB8888** (32 bpp, `blue.offset = 0`, red at 16)
* **RGB565** (16 bpp, `green.length = 6`)

Note that viv's fb-snapshot background (step 12) always assumes 4 bytes per pixel.
The firmware's `EarlyDisplayConfiguration` writes packed 800-pixel rows to `/dev/fb0`. On the
emulator's 1600-wide framebuffer, two consecutive stock pages would appear stacked in one frame.
The temporary overlay pads each row of the selected monochrome splash with a black cluster half.
At handoff, `sw-output` clears the visible screen and all viewports so the splash cannot persist
behind clients. Uncovered areas stay black unless a background image is configured.

### 6.3 Config keys (**[C]** for the names; how lists are parsed is **[I]**)

| key | meaning |
|---|---|
| `fb` | One fbdev path, which gives one output (id 0). Tried first. |
| `fb.0` … `fb.9` | Used if `fb` is missing. Counted while consecutive keys exist, up to 10, giving `num_outputs`. Output ids are assigned densely: a device that fails to open does not consume an id. `fb = a, b` in the file is presumably stored as `fb.0`/`fb.1` (help text `fb = <fbdev-0>, <fbdev-1>, ...`; the generic option help says `key=val1[,val2[,val3]]`). |
| `output-N-origin.0` / `.1` | Global x / y of output N. Read only if `wlxs_config_has_any("output-N-origin")`. If either is missing, the origin falls back to `(0, 0)` with an error. `N` is asserted to be at most 8. |
| `output-N-geometry.0` / `.1` | Physical width / height in mm. The fallback is `vsi.width`/`vsi.height` if > 0, else `xres/3` / `yres/3`. The unit's config has `output-0-geometry = 160, 90`. |
| `output-N-vsync` | vsync interval (vsyncs per repaint). Default 1. Can be changed at runtime with `xs_output.set_refresh_interval` (≤ 99). |
| `background` | Optional image path for all outputs. |

The key templates are stored as `"output-x-origin\0x"`. The plugin patches byte 7 to the digit, byte 15 to
`.` and byte 16 to `0`/`1`, which yields `output-0-origin.0`. **[C]** (raw bytes at 0x9e8c)

### 6.4 ioctl summary

| ioctl | value | when |
|---|---|---|
| FBIOGET_VSCREENINFO | 0x4600 | setup |
| FBIOPUT_VSCREENINFO | 0x4601 | setup, only if `yres_virtual < 2*yres` |
| FBIOGET_FSCREENINFO | 0x4602 | setup |
| FBIOBLANK | 0x4611 | setup (unblank) |
| FBIOPAN_DISPLAY | 0x4606 | every frame when double-buffered (toggles `yoffset` between 0 and yres) |
| FBIO_WAITFORVSYNC (named "MXCFB_WAIT_FOR_VSYNC" in viv) | 0x40044620 | vsync worker, arg 0 |

### 6.5 `xs_output_control` (private protocol, created by viv at init end, `FUN_00018144`; **[C]**)

```
interface xs_output_control v1 { request get_xs_output(new_id xs_output, object wl_output) }   // sig "no"
interface xs_output         v1 { request destroy();  request set_refresh_interval(uint n) }     // sig "", "u"
```

* The global is created with user data NULL.
* `get_xs_output` takes the `wlxs_output` from the `wl_output` resource's user data.
* `set_refresh_interval` sets `vsync_interval` when `n <= 99` and logs otherwise.

The replacement may omit this protocol unless an HMI client binds it. Whether any client does is **[U]**.

---

## 7. Minimal replacement

The smallest set that lets winston start and show shm clients on one or two framebuffers:

1. **Exports**
   * `wlxs_viv_output_plugin_info`: `{"0.13.2 161130", "...", help}`. Optional, but recommended.
   * `wlxs_viv_output_plugin_init(compositor, config)`
   * The file name must be `libwlxs-viv-output.so`, or the plugin goes by its own name in the config's
     `plugin` list, with file and symbol names derived from that (§1.1; `libwlxs-sw-output.so` does).
   * Leave winston's `wlxs_*` and the `wl_*` symbols undefined. They resolve against winston, which is
     linked `-rdynamic`, and against `libwayland-server.so.0`. Do not link with `-z defs`.
2. **Plugin object**
   * a `#[repr(C)]` header `{destroy, name, link, dl_handle}` followed by private state
   * `destroy` tears down the outputs (`wlxs_output_fini`, then free the buffers, `munmap`, `close`) and
     then frees the object
3. **Output object** (one per fb)
   * a `#[repr(C)]` 0x3c-byte `wlxs_output` base, then private state (fb fd, mmap, vsi/fsi, damage region,
     shadow, state, timer)
   * Set `x`, `y`, `implementation` and `id` first, then call `wlxs_output_init(o, compositor, bind_cb)`.
   * Implement `bind_cb` to send the wl_output `geometry` and `mode` events.
4. **Implementation table.** Provide every slot from 0x00 to 0x38, plus 0x48, 0x4c and 0x50:
   * get_width / get_height
   * damage: union into the damage region
   * trigger_update: the state machine
   * set_background: may be a stub
   * create_buffer: `calloc` header + w·h·4 pixels, with the alpha and premultiplied flags
   * wrap_buffer: return NULL
   * buffer_update: no-op
   * buffer_load: memcpy rows
   * buffer_free: free everything
   * buffer_width / buffer_height
   * buffer_get_pixel: return the real pixel
   * buffer_has_alpha
   * buffer_read_pixels
   * screenshot, read_pixels, update_pending
   * NULL for 0x3c, 0x40 and 0x44
5. **Repaint (idle callback)**
   * `wlxs_compositor_frame_update(c, o)`
   * if there is damage:
     * paint the background, or clear the damaged area to black
     * `wlxs_output_repaint(o, draw_view)`, with `draw_view` as in §3.3: plain path and stretch path,
       copy vs. blend as in §2.3
     * present: copy the damaged rects from a private XRGB8888 shadow to the fbdev mmap, converting to
       RGB565 if needed. Single-buffering avoids depending on `FBIOPUT_VSCREENINFO` / `FBIOPAN_DISPLAY`
       support in an emulated fbdev.
     * clear the damage
   * `wlxs_output_post_frames(o)`
   * throttle with a timer (§5)
6. **Initial frame.** Damage the whole output and call `trigger_update` after setup. Otherwise nothing is
   drawn until the first client commit.
7. **Do not** call into winston from another thread. Everything above runs on the main loop.

What can be skipped: the vsync threads and pipe, double buffering and panning, `xs_output_control`,
hardware cursors, `set_background`, the custom draw and begin-repaint hooks, and non-shm buffers (EGL
clients will not work with any software plugin).

**Alternative approach (not chosen; listed for completeness).** Keep the original `libwlxs-viv-output.so`
and provide a fake `libGAL.so` implementing the ~35 `gco*` calls it imports in software. Every call site
and its arguments are visible in the decompilation. The plugin also needs:

* `access("/dev/galcore", R_OK|W_OK) == 0`, so a dummy file is required
* `gcoOS_DeviceControl` to return version 4.6.9.x
* `libwayland-viv.so.0` (for `wl_viv` buffers)

This avoids re-implementing `draw_view` (§3.3), which is the only part of the ABI that depends on winston's
internal view and surface layout.

---

## 8. Open questions / unverified points

1. The real body of viv `buffer_get_pixel`: Ghidra pruned blocks and only shows `return 0xff000000`. It does
   not matter for a replacement, which should return the real pixel.
2. Signatures of the hw-cursor slots (0x3c, 0x40, 0x44). The winston wrappers have no callers, so NULL is
   safe.
3. ~~Whether `wlxs_load_image` returns premultiplied pixels.~~ **Resolved [C]:** it does not. It decodes with
   libpng (strip 16 bit, palette and gray expansion, tRNS to alpha, filler 0xff after the color, BGR order)
   and never premultiplies, so the result is straight-alpha ARGB8888, rows contiguous, `stride` = libpng's
   row bytes (`width·4`). The pixels are one malloc'd block, to be `free`d. Note that the rootfs's
   `/usr/share/wayland/wallpaper.png` is fully transparent (alpha 0 everywhere): as a background, copied
   without blending, it shows black.
4. ~~How the config parser stores `key = a, b`.~~ **Resolved [C], verified in the emulator:** the parser
   (winston `FUN_000113a8`) splits each value at `,` and stores a single value under `key`, and a list as
   `key.0`, `key.1`, ... (index digit `i % 10`). Leading and trailing whitespace is trimmed. Keys are global;
   the file has no sections.
5. Output struct +0x128 (viv): its purpose is unknown, and it is unused by the code that was examined.
6. That plugins are destroyed in reverse load order (inferred from `wl_list_insert` semantics).
7. Whether any NAC HMI client binds `xs_output_control` or uses `wl_viv` (EGL) buffers instead of `wl_shm`.
   Under a software plugin, EGL clients receive `no_memory` on attach. Observed with `libwlxs-sw-output.so`
   (no `xs_output_control` global): the HMI's surface manager (`UISM`) connects, enumerates the globals
   (`wl_compositor`, `wl_subcompositor`, `wl_shell`, `wl_shm`, `wl_seat`, `wl_ivi_shell`, `wl_ivi`, two
   `wl_output`, `screenshooter`) and stays connected without complaint; other clients connect and hang up
   (winston logs `client N disconnected: hangup`), and `conn_mirrorLink.out-platformwayland` crashes. No
   client has put pixels on screen yet (they render with Vivante EGL; software EGL is the "client
   graphics" item of the roadmap in [emulator.md](emulator.md#roadmap)).
8. viv's fb-snapshot background assumes a 32-bpp fb. The behaviour on 16-bpp fbs is untested.
9. Whether `wlxs_output_repaint`'s `cursor_views` are ever populated on the unit (cursor plane). Not with
   `pointer = ...` set and no pointer device: nothing was drawn.

### Verified in the emulator (`libwlxs-sw-output.so`)

* §1.1: a plugin under its own name loads: `plugin = ..., sw-output, ...` opens `libwlxs-sw-output.so` and
  finds `wlxs_sw_output_plugin_info` / `wlxs_sw_output_plugin_init`; `--help` lists its info and help lines.
  Only the version prefix `0.13.` matters.
* §2.1: with `screenshot` (0x48) NULL, `weston-screenshooter` gets a correct image of both outputs through
  the `read_pixels` (0x4c) fallback, called with `(0, 0, shm_width, shm_height, shm_stride, shm_data)`.
* §4.2: two outputs from `wlxs_output_init` give two `wl_output` globals; ids 0 and 1, origins as configured.
* §5: the timer-driven state machine without threads keeps winston responsive; `wayland.service` (systemd
  `Type=notify`, `WatchdogSec=10`) stays active, so winston's watchdog pings are unaffected.
* §6.1: unlike viv, the replacement never calls `FBIOPUT_VSCREENINFO`/`FBIOPAN_DISPLAY`; virtio-gpu's fbdev
  emulation (32 bpp XRGB8888, `pixclock` 0) works single-buffered with plain writes to the mapping.
