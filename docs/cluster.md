# Instrument cluster

The Citroën C4 Grand Picasso II (B78) has a 12-inch panoramic instrument cluster — a separate ECU
on the vehicle's comfort CAN bus. The head unit drives two distinct inputs to it:

1. **LVDS2 video (`800 × 480`)**: the right-hand configurable map pane, rendered directly by the
   navigation engine (`GenKit`) via Vivante fbdev-EGL (not Wayland) into the right half
   `(800, 0, 800, 480)` of `/dev/fb0` and shown in the cockpit's `lvds-navigation` area
   ([dashboard.md](dashboard.md)).
2. **Outgoing CAN frames**: audio/radio/media/phone/projection info, turn-by-turn navigation
   guidance, road speed limits and clock frames written over `/dev/vuc_can`.

Each fact below is labelled by its source: **from firmware code** (read from the unit's binaries
and libraries), **from reference photos** (photos of the real car's cluster), **inferred** (not
confirmed directly in firmware code or on a live bus), or **seen live** (observed during a live
emulator boot).

**Bit notation:** all field positions in this document and in `crates/nac-cluster` use big-endian
MSB-first numbering `B<byte>.<bit>`, where bit `0` is the most significant bit (`0x80`) of that
byte and bit `7` is its least significant bit (`0x01`), matching `crates/nac-vuc/src/can.rs`.

## Transport path (from firmware code)

Every outgoing CAN frame leaves the SoC through `/dev/vuc_can` (VUC channel `0x02`) via
`SensorFramework` and `libCanPlugIn.so`:

- **Standard CAN frames (`op = 0x01`)**: written as `42 01 <id_hi> <id_lo> <len> <data…>` (up to
  8 data bytes).
- **Segmented USDT CAN frames (`op = 0x02`)**: written as `42 02 <id_hi> <id_lo> <len> <data…>`
  with `len` up to ~124 bytes. The firmware writes the complete reassembled payload in one
  `/dev/vuc_can` frame (**from firmware code**); that the VUC handles ISO-TP segmentation on the
  real bus is **inferred**.

No other `/dev/vuc_*` device carries cluster data. On the emulated VUC, `nac-vucd` parses both
`op = 0x01` and `op = 0x02` (`nac_vuc::can::FirmwareFrame::Transmit`) and forwards every
transmitted frame over the VUC link as `can <id:03x> <hex>` ([vuc.md](vuc.md)).

## Outgoing CAN frames for the cluster

Unless marked **inferred**, frame IDs and bit positions below come **from firmware code**
(`libCanPlugIn.so`, `SensorFramework`, `libAfwNavExport.so`, `libNavigationAppLogicLib.so`,
`libMediaAppLogic.so`, `libPhoneAL.so`, `libCarPlayAL.so`, `libAndroidAutoAppLogic.so`,
`libMirrorAppLogic.so`, `CarInfo`).

### Audio, radio, media, phone and projection (`0x328`, USDT)

Assembled by `SensorFramework`'s export component from `IAppExportService` clients when the media
export to the cluster is enabled in the car's calibration (`ERG_OVIP_BTEL_OPTION_EXPORT_MEDIA_000`,
off in the firmware's factory defaults). `B0.0` (4 bits) selects the source type; text fields are
UTF-8 up to 90 bytes (FM radio frequency, station name, seeking and mute **seen live**):

| `B0.0` (4b) | Source | Fields |
|---|---|---|
| `0` | Radio / tuner | `B0.5` (2b) tuner state, `B0.7` (1b) mute; `B1.0` (1b) seeking, `B1.1` (3b) news, `B1.4` (1b) TA, `B1.5` (3b) band (`0`/`1` FM, `3` DAB, `5` AM); `B2.0` (4b) preset (`1..=15`); `B2.5` (11b) frequency/channel (`0x7ff` invalid; FM `50 000 + raw × 50` kHz, AM `raw` kHz, DAB channel index); `B4..` station name |
| `1` | Phone call | `B1.4` (2b) call count (`0..=3`), `B1.6` (2b) active call index (`0..=3`); `B2..` caller name or number |
| `2` | Media | `B0.4` (3b) device (`0` CD, `1` CDC, `2` AUX, `3` USB/iPod, `4` Jukebox, `5` Bluetooth), `B0.7` (1b) mute; `B1.0` (1b) seeking, `B1.1` (4b) disc, `B1.5` (1b) disc error, `B1.6` (2b) format; `B2.0` (16b) track (`0xffff` invalid; `0` also treated as unavailable, **inferred**); `B4.0` (16b) total tracks (`0xffff` invalid; `0` unavailable, **inferred**); `B6..` track title |
| `3` | None / off | Single byte `0x30`; clears the active audio source |
| `4` | Projection | `B0.4` (3b) projection kind (`5` MirrorLink, `7` Android Auto from firmware code; `6` CarPlay **inferred**), `B0.7` (1b) mute; `B1.0` (6b) secondary media code; `B7..` label |

### Navigation status and speed limit (`0x169`, `0x1e9`, `0x129`, standard)

Sent by the navigation application via `libAfwNavExport.so`:

| CAN ID | Message | Fields |
|---|---|---|
| `0x169` | `InfoNav` | `B0.0` (1b) active, `B0.1` (1b) calculating, `B0.2` (6b) pre-instruction pictogram (`63` invalid), `B1.2` (14b) altitude, `B3.0` (1b) arrival flag, `B3.1` (1b) arrival time icon, `B3.2` (14b) arrival distance (`0x3fff` invalid; whole km **inferred**), `B5.0` (13b) pre-instruction distance (`0x1fff` invalid), `B6.5` (5b) arrival hour (`31` invalid), `B7.2` (6b) arrival minute (`63` invalid) |
| `0x1e9` | `InfoNav2` | `B0.0` (8b) speed limit in km/h (`0xff` none; `0` and `>250` also treated as none, **inferred**), `B1.0` (8b) advised speed, `B2.0` (4b) radar pictogram, `B2.4` (1b) speed-limit display authorization, `B3.0` (6b) second radar pictogram, `B4.0` (8b) time to next traffic event, `B5.0` (8b) distance to next traffic event |
| `0x129` | `InfoNav3` | `B0.0` (24b) 3-byte ASCII country code, `B3.0` (8b) distance to next intersection, `B4.0` (8b) distance to next radar, `B5.0` (1b) speed-limit type, `B5.1` (1b) driving side, `B5.2` (4b) route form, `B5.6` (2b) built-up area, `B6.0` (3b) driving-direction lanes, `B6.3` (2b) opposite-direction lanes |

Metric distance codes (5-bit in guidance frames, 13-bit in `0x169`) follow the navigation export
library's non-linear step table (**from firmware code**):

- `0..=9`: `0..90 m` in `10 m` steps
- `10..=15`: `100..350 m` in `50 m` steps
- `16..=28`: `400..2800 m` in `200 m` steps
- `29..`: `(code − 26) km`

### Turn-by-turn guidance (`0x3a1` standard; `0x229` and `0x0a9` USDT)

| CAN ID | Variant | Fields |
|---|---|---|
| `0x3a1` | `NavRosace` (standard) | `B0.2` (1b) active, `B0.3` (5b) distance (`31` invalid), `B1.0` (8b) approach bargraph bitmask, `B2.0` (30b) fifteen 2-bit intersection segment angles, `B5.6` (1b) roundabout mask, `B6.2` (6b) maneuver pictogram (`63` invalid) |
| `0x229` | MATT Gen 1/2 (USDT, `B0.0` 2b type `1..=3`) | Type `1` (`NavZoom`): `B0.2` (1b) active, `B0.3` (5b) distance, `B1.0` (8b) bargraph, `B2.0` (30b) segment angles, `B5.6` (1b) roundabout, `B6.2` (6b) pictogram, `B7..` street name (≤71 B UTF-8). Type `2` (`NavNomRue`): `B0.7` (1b) mapped flag, `B1..` street name. Type `3` (`NavLane`): `B1.0..B4.7` eight 4-bit lane codes, `B5.0` (4b) crossroad type, `B5.4` (4b) junction-view type, `B6.0` (8b) bargraph, `B7.0` (5b) distance, `B7.5` (2b) junction pictogram, `B7.7` (1b) active, `B8..B23` exit street (≤15 B), `B24..` road panel (≤99 B) |
| `0x0a9` | MATT Gen 3 (USDT, `B0.0` 4b type `1..=3`) | Type `1` (`Nav2Zoom`): `B0.4` (1b) active, `B1.0` (5b) distance, `B1.5` (8b) bargraph, `B3.0` (30b) segment angles, `B11.0` (1b) roundabout, `B11.2` (6b) pictogram, `B12.0..B15.7` eight 4-bit lane codes, `B23..` street name (≤71 B). Type `2` (`Nav2NomRue`) and Type `3` (`Nav2JV`): decoded with the same field layouts as `0x229` types 2 and 3 (**inferred** from matching setter structure in `libAfwNavExport.so`) |

**Dynamic intersection rose (`0x3a1`, `0x229` type 1, `0x0a9` type 1, seen live):** for normal road
junctions the navigation app leaves the 6-bit pictogram `0` and encodes the junction in the fifteen
2-bit rays starting at `B2.0` (`0x3a1`, `0x229`) or `B3.0` (`0x0a9`): `0` = absent, `1` = passive
road arm, `2` = active maneuver exit arm (`3` treated as absent). Segments `1..=15` step
counter-clockwise in 22.5° increments from the implicit 6 o'clock approach stem (`4` = 3 o'clock
right, `8` = 12 o'clock straight ahead, `12` = 9 o'clock left).

**Maneuver pictogram codes (`1..=62`, inferred; `7` right turn seen live in `0x169`):**
`nac-cluster` groups raw 6-bit pictogram codes into coarse visual categories (proceeding straight,
slight/90-degree/sharp turns left or right, U-turns, exits, roundabouts, and arrival flags); codes
`39..=62` remain unmapped (`Other`) and render as a neutral non-directional marker rather than a
guessed turn arrow. Most individual codes outside `7` have not yet been observed live.

**Lane guidance nibbles (`0x229` type 3, `0x0a9` types 1 and 3):** `nac-cluster` preserves the
eight raw 4-bit codes, but the per-lane direction and highlight bit encoding is **unknown**, so
the dashboard does not draw lane arrows.

### Clock (`0x276`, standard)

The awake host BSI sends the cluster its `0x276` broadcast directly each second
([vuc.md](vuc.md)). The cluster ignores
incomplete broadcasts, flashing time and year offsets above 125. The host routes
`0x39b` time-setting requests to the BSI. The cluster sees the adjusted time on
the next `0x276` broadcast.

Captured `0x39b` setting requests carry eight bytes (DLC 8). For example,
`9a 0c 13 15 11 00 00 00` requests 19 December 2026 at 21:17. The five calendar
fields match the broadcast below. Bit 11 marks flashing time on the broadcast.
Its meaning on the request is unknown, so the BSI ignores it.

| CAN ID | Fields |
|---|---|
| `0x276` | `B0.1` (7b) year offset (`+2000` epoch **inferred**; valid offsets `0..=125`), `B1.4` (4b) month (`1..=12`), `B2.2` (6b) day (`1..=31`), `B3.3` (5b) hour (`0..=23`), `B4.2` (6b) minute (`0..=59`) |

### Personal view widgets (`0x2d7` and `0x2e9`, standard)

The cluster advertises which widgets its *Personal* view supports in `0x2d7` (`B0.7..B2.3`,
MSB-first, alongside `THEME_ACK` at `B0.2` and `CLUSTER_DISPLAY_MODE` at `B0.4`):

| `0x2d7` bit | Wire ID (`0x2e9`) | Widget |
|---|---:|---|
| `B0.7` | `11` | Tachometer (*Drehzahlmesser*) |
| `B1.0` | `1` | Driving aids (*Fahrassistenzsysteme*) |
| `B1.1` | `2` | Blank (*Leer*) |
| `B1.4` | `5` | Engine temperature (*Motortemperat.*) |
| `B2.1` | `8` | Embedded navigation window (*Navigation*) |
| `B2.3` | `10` | Trip computer (*Bordcomputer*) |

The head unit sends the chosen left/right pair on `0x2e9` alongside the requested theme in byte 0:
`B1.2` (5b) left slot `P1`, `B1.7` (1b) `DisplayPersoMode` (touchscreen customization screen open),
and `B2.0` (5b) right slot `P2`. `nactwin` honours `0x2e9` verbatim once received, defaulting to
`(Navigation, Drehzahlmesser)` before the first `0x2e9`, and leaves view switching to the `MODE`
wheel.

### Other outgoing CAN frames

The head unit also defines outgoing standard CAN frames for audio level/status (`0x1a5` volume
`0..=30`, `0x165` status flags, `0x1e5` EQ/fader), cluster auxiliary personalization (`0x329`),
and BSI/climate/park-aid/CDC messages (`0x224`, `0x1a9`, `0x19b`, `0x364`, `0x1db`, `0x01c`,
`0x131`, `0x15b`, `0x069`, `0x385`, `0x3a4`, `0x264`). `nac-cluster` currently ignores them.

## What the real cluster displays

- **Top header bar (from reference photos and real-car video):** ambient temperature on the left
  (vehicle sensor, not sent by the head unit), active audio/radio/media/phone source icon and label
  in the centre-right slot (`cl-radio`; broadcast radio shows the station name alone when RDS PS /
  DAB text is present, falling back to the frequency when unnamed), and `H:MM` clock on the far
  right (`cl-clock`, without a leading zero on single-digit hours). The real cluster's use of the
  BSI clock is **inferred** from PSA bus behaviour. The header bar, accents, selection highlight
  and (for full-colour themes) gauge backdrop follow the active colour theme selected on the
  touchscreen (**observed** for themes 1–4; themes 5–8 and the pre-start backdrop **inferred**;
  see [dashboard.md](dashboard.md)).
- **Speed-limit sign (from reference photos; display gate from firmware code):** circular
  ice-white sign with red border and dark digits in the lower-right of the left instruments pane
  (`cl-speed-limit`), gated by `0x1e9`'s speed-display authorization bit; when no authorized
  numeric limit is active and `Vehicle.settings.speed_advisor` is enabled, the cluster shows the
  idle `---` disc from `cl-speed-limit`.
- **Right configurable zone (from reference photos, firmware code and seen live):** in Navigation
  view the cluster displays the head unit's LVDS2 map video (`800 × 480`), rendered directly by
  `GenKit` via Vivante fbdev-EGL when enabled by vehicle coding (`VIDEO_OUT`, `ECRAN_SECOND`) and
  requested over CAN `0x2d7` (`cluster-display`, see [vuc.md](vuc.md) and
  [dashboard.md](dashboard.md)). The head unit acknowledges active video-out on `0x2e9` (**seen
  live**). When navigation export coding keys are enabled, the navigation app simultaneously
  transmits CAN turn-by-turn guidance (`0x169`, `0x1e9`, `0x129`, `0x3a1`, `0x229`, `0x0a9`, **seen
  live**). Whether this specific 12-inch cluster also renders those CAN guidance frames in non-map
  views — or whether they target a head-up display or non-LVDS clusters — is **inferred**.
- **Audio volume (`0x1a5`), audio status (`0x165`) and road context (`0x129`):** whether the real
  cluster flashes transient volume pop-ups from `0x1a5` is **inferred** (not yet observed); none
  of these three frames are rendered in the cockpit.

## In the emulator

- **Pure decoding (`crates/nac-cluster`):** `Cluster::apply(id, data)` decodes `0x328`, `0x276`,
  `0x2e9`, `0x169`, `0x1e9`, `0x3a1`, `0x229` and `0x0a9` into typed Rust structs with uniform
  MSB-first bit extraction (`read_bits`), bounds checks, text-length caps, control-character
  sanitization and zero panics on arbitrary inputs. Complementary zoom and lane/JV frames for the
  same maneuver accumulate without overwriting each other, and stale complementary fields clear
  when the maneuver changes or deactivates.
- **Staleness:** decoded state is retained until updated or cleared by subsequent frames, or
  until the VUC link reconnects, the watchdog resets the unit, or the ignition switches off.
  Periodic frame timeouts are not modelled yet because live bus rates have not been measured.
- **VUC link (`crates/nac-vuc`):** `controller::Vuc::can_frame` forwards `FirmwareFrame::Transmit`
  (`id <= 0x7ff`) as `GuestMessage::Can { id, data }` (`can <id:03x> <hex>`), and `ControlLink`
  delivers typed events (`Connected`, `Watchdog`, `Can`) to the host callback while logging and
  dropping malformed lines.
- **Host session (`crates/nactwin/src/vuc.rs`):** `VucSession` owns the `ControlLink` together
  with its `Cluster` state and bounded watchdog queue (`VecDeque`), waking the UI only when
  decoded state actually changes and discarding state atomically when the link is replaced or
  dropped.
- **Dashboard rendering (`crates/nactwin/src/dashboard/cluster/`, `cluster_fonts.rs`):** loads
  `assets/fonts/Cluster-layout.json` and registers the bundled SIL OFL 1.1 static faces in
  `Dashboard::new` (`Cluster260-Regular.ttf` for figures, gear and the pre-start `CITROËN`
  wordmark, `Questrial-Regular.ttf` for audio labels and guidance text). Replaces only the layout's
  path ranges in each modelled layer while keeping units, icons, ticks and the speed-tape bar; fits
  each run by visible ink bounds so right-aligned figures grow left and the station name grows
  right. Car-owned readings (speed, derived speed-tape scale, gear, outside temperature, trip,
  odometer) share the `nac_vuc::can::Vehicle` model and parked defaults with the emulated VUC (with
  ignition synchronized over the VUC link); head-unit fields (`0x328` audio, `0x1e9` speed limit)
  render nothing when absent or cleared. The ignition self-test's `service` card (oil level and
  service due in km and weeks) is fixed artwork from `cluster-motion.json` rather than live car
  data. Likewise, the *Anzeigen* view's `Sofortinformationen` trip-computer readings (`440 km`,
  `--- L/100`, `00:00 min:s`), the vertical `tr/minx100` rev-tape idle position and the *Personal*
  view's circular `tr/min x1000` tachometer idle position (`875 RPM` when ignition is on, `0` when
  off) are fixed readings. *Personal* uses the same trip readings. Its *Motortemperat.* gauges
  show cold coolant and oil (below 50 °C, both bars empty). The two fills are independent and
  their scale above 50 °C is provisional. *Fahrassistenz* shows *Abstandsregelung / Normal*.
  The car model supplies neither temperatures nor the cruise-control following distance.
  On-screen wording such as `Calculating...`, `[TA]`, `(MUTE)`, `ETA`, `...`, `Call` and `#n` are
  emulator placeholders rather than verified cluster strings.
- **Live LVDS2 video and CAN guidance fallback (on by default; `--no-cluster-guidance` to
  disable):** `nactwin` enables the cluster's LVDS2 feed explicitly when the cluster is in
  `FullScreen` (*Navigation*) or `Window` (*Personal* with a *Navigation* widget) mode on `0x2d7`
  and the right half of `/dev/fb0` has received fresh damage since the last mode change (dropping
  the stale texture on any mode change). Matching the reference car's coding,
  `ERG_OVIP_EXPORT_NAV_VIDEO_FULL_{WIDTH,HEIGHT}` are coded to `768 × 400` (`0x0300 × 0x0190`,
  3D buildings enabled, reticle height `50` px) and
  `ERG_OVIP_EXPORT_NAV_VIDEO_FENETRE_{WIDTH,HEIGHT}` to `384 × 400` (`0x0180 × 0x0190`, reticle
  height `40` px). The head unit renders both modes anchored at the top-left `(0, 0)` of `/dev/fb2`
  (**seen live**), and `nactwin` crops the `800 × 480` texture to `(768/800, 400/480)` in
  `FullScreen` and `(384/800, 400/480)` in `Window` mode. On CAN navigation export, `BT5`
  (`VITESSE_LIMIT`), `D9G` (`EXP_NAV_CSR`) and `D9H` (`EXP_NAV_CAR`) are coded `0x00` as in the
  car while `D9I`, `DLD` and `DM4` stay `0x01`: active routes still emit `0x169`, `0x229`, `0x0a9`
  and `0x129` guidance frames, while `0x1e9` leaves the map speed-limit field invalid (`0xff`,
  display authorization `0`) because the car's front camera (MFC, not yet emulated) supplies road
  sign limits instead of the map database (**seen live**). Until a live LVDS2 frame arrives in
  `FullScreen`, the right pane shows the dark waiting backdrop with sparse hatched bricks and the
  unmapped-area notice (*Nicht kartographierter Bereich* in German, *Unmapped area* in English)
  when idle, or CAN turn-by-turn guidance (maneuver pictogram or dynamic 15-segment intersection
  rose, 8-segment bargraph, distance, street name and ETA) when a route is active; in `Window`
  mode the *Navigation* half-pane similarly shows CAN turn-by-turn guidance when a route is active
  and falls back to the sparse hatched backdrop when idle. Passing `--no-cluster-guidance`
  disables the CAN guidance fallback.
- **Attach mode (`--vnc <addr> --vuc <addr>`):** attaches `nactwin` to an externally running
  emulator's VUC link (for both controls and cluster CAN frames).

## Status

- **Working:** `nac-cluster` decoders (including the 15-segment dynamic intersection rose),
  `nac-vuc` `can <id> <hex>` forwarding, CAN `0x2d7` (`cluster-display`) mode requests and shared
  `Vehicle` model, `VucSession`, `soft-gpu` Vivante fbdev-EGL blitting into `/dev/fb0`
  `(800, 0, 800, 480)`, `nactwin` ten-field cluster lettering with bundled open fonts
  (`Cluster260-Regular.ttf` and `Questrial-Regular.ttf`), speed-limit rendering, default-on CAN
  turn-by-turn guidance fallback (`--no-cluster-guidance` to disable), dynamic OKLCH cluster theme
  recolouring with mosaic transition (themes 1–4 observed, 5–8 and pre-start inferred), and
  `--vnc --vuc` attach mode.
- **Verified:** unit and fuzz tests in `nac-cluster`, `nac-vuc`, `nac-image`, `soft-gpu` and
  `nactwin` (`make check`); live headless QEMU boot with maps and `soft-gpu` capturing live
  `768 × 400` (`FullScreen`) and `384 × 400` (`Window`) dark-theme `GenKit` LVDS2 3D-building map
  frames alongside real outgoing `NavigationApp` CAN frames (`0x129`, `0x169`, `0x1e9`, `0x229`,
  `0x0a9`, `0x2e9`, `0x3a1`) on an active route (**seen live**); live headless QEMU boot with the
  media export to the cluster enabled capturing real outgoing `0x328` FM radio frames (frequency,
  RDS station name, seeking and mute, **seen live**); headless rendering of live LVDS2 frames and
  decoded live CAN guidance frames.
- **Open:** live captures of the remaining `ManeuverPicto` codes (beyond `7`), `0x328` CarPlay
  code, the meaning of `0x39b` flags outside the calendar fields, per-lane nibble encoding
  in `0x229`/`0x0a9`, and periodic frame repetition rates for staleness timeouts.
