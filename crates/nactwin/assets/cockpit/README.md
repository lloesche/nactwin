# Cockpit artwork

Vector drawings of the cockpit of a Citroën C4 Grand SpaceTourer, which the dashboard app draws
(`src/dashboard/art`). The artwork was commissioned for this project and drawn from photos of the
car; it is MIT licensed like the rest of the repository.

| File | Content |
|---|---|
| `cockpit.json` | The whole 16∶9 scene on a 2688 × 1512 canvas: dashboard, instrument cluster, vents, centre console, steering wheel at rest, and a laptop on a serial cable. Layers in drawing order, the two LVDS screen areas, the laptop's console area, hit boxes of the panel keys, and the matrix that places the steering wheel. |
| `laptop-lid.json` | Laptop hinge motion, clickable edges and closed lid. |
| `pedals.json` | Brake and accelerator, footwell placement, pressure curves and travel. |
| `paddles.json` | Column paddle centers, moving chrome ranges and pull timing. |
| `head-unit.json` | The START/STOP button (rest and inward-pressed into its dark socket, with `hs-roll` edge-shadow opacities and pre-scaled pressed lettering) and the volume knob (released and one-piece pushed, eight phases of its ridged grip each, plus `powerRotation` pivots and wrap angles for cumulative power-symbol rotation) in scene coordinates, replacing the scene's layers of the same name. |
| `gear-lever.json` | Column selector poses, hit polygons and manual detent tuning for the matching lever layer in `cockpit.json`. |
| `wheel.json` | The steering wheel in its own coordinates: a base drawing and the poses of its fourteen controls (rockers at rest or tilted either way, keys at rest or pressed, rollers released or pushed in eight phases), with their hit outlines. |
| `pre-start.json` | The upper instrument panel's pre-start screen in scene coordinates ("Betätigung der Bremse + START drücken" with frosted pedal and START medallions plus separate `pre-start-text`, passenger airbag status, parking-brake lamp, trip and odometer), its Citroën welcome composition (`welcomeOrder`: chrome chevrons, warm glow and outlined wordmark), and local-space lettering boxes (`fields`, `localToScene`), drawn in place of the normal cluster layers while the car is awake with the ignition off. |
| `cluster-motion.json` | Independent upper-cluster animation parts and ordered layer recipes (`recipes`) in scene coordinates (night backdrop, dark-mode overlays and `minimal-halo`, `pane-divider`, `left-tiles` with repeatable `left-hatch`/`tile-hatch`, MODE drawer selection bar and German menu labels, eight mosaic brick shades, Fahrhilfen and split-ACC road stacks, Anzeigen trip card and moving rev tape, transparent service card, self-test and six-bulb check lamps, `fuel` bar, and `type` text/speed-tape replacements with `fields`) together with the measured timing tables (`timing`) for the MODE drawer, highlight glide/wrap, 6×10 mosaic view change and ignition sweep. |
| `personal-widgets.json` | Commissioned Personal instruments drawn from the car's cluster. The ordered recipes separate the tachometer needle, coolant and oil fills, trip readings, assistance bands, vehicle and German lettering. Field boxes, slot coordinates, the divider and gauge geometry accompany the paths. |
| `personal-background.json` | Matching full-pane artwork for Personal. A dark field and sparse tinted, diagonally hatched tiles share one draw order and three theme fills. |
| `overhead.json` | Commissioned overhead console roof panel in scene coordinates, centred above the upper display: the graphite housing (`oh-panel`), the two momentary buttons (Assistance on the left, red SOS on the right) with rest and inward-pressed poses and hit ellipses, and posed lighting overlays (`lights.assistance`, `lights.sos`, and the recessed SOS status LED `lights.indicator`). |
| `key-fob.json`, `key-fob.svg` (source drawing) | The smart key fob resting over the backup reader slot below START/STOP in scene coordinates: three full overlay layers (`idle`, `lock-pressed`, `unlock-pressed`) and the closed hit outlines of its lock and unlock buttons (the boot button and mechanical key release are visual only). |
| `cluster-regulation.json` | Cruise control and speed limiter artwork in scene coordinates, replacing `cl-cruise` in place while keeping `cl-speed-limit` independent: six ordered recipes (`cruise`/`limit` × `selected`/`active`/`paused`), outlined set-speed numerals `set-30` through `set-180`, and per-state tint colours (`selected`, `active`, `paused`). |

The drawing files share one format: layers are lists of paths with absolute `M`/`L`/`Q`/`C`/`Z`
commands, filled and stroked with colours or with linear and radial gradients from the file's
own gradient table (each with a matrix into drawing coordinates), with opacity, dashes, caps,
joins and fill rule. The cluster's and pre-start screen's layers include example readings
(temperature, clock, radio station, speed, gear, fuel, trip and odometer, warning lamps). The
app keeps the units, icons and scale bars from the modelled layers and replaces each value's
path range (or `pre-trip` / `pre-odometer` layer) with live text rendered in the bundled SIL
OFL 1.1 fonts under `../fonts/` (`Cluster260-Regular.ttf` from Science Gothic and
`Questrial-Regular.ttf`, see `../fonts/README.md`); unmodelled warning lamps stay hidden.
