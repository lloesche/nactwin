# App icon

A car, half drawn and half pixels. `nactwin.svg` is the master; the others are exported from it,
with a version drawn by hand for 16 pixels.

| File | Used for |
|---|---|
| `nactwin.ico` | Windows: `build.rs` puts it into `nactwin.exe`, for the Explorer, the window and the taskbar |
| `nactwin.icns` | Mac: `release/pack-app.sh` puts it into the app bundle; it has Apple's margins |
| `nactwin.png` | Linux: the window |
