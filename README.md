# LiteMotion

A lightweight desktop renderer for **Alight Motion / Ultra Motion presets**,
written in Rust and built on the effect system recovered from
`Ultra Motion 8.0.1(0).apk`.

Paste a share link (or open a preset `.xml`), scrub the timeline, and export
1080p/60 MP4 on the laptop GPU through OpenGL (`eframe` + `glow`).

## Build & run

Requires a Rust toolchain, an OpenGL 3.3 driver, and `ffmpeg` on `PATH` for
video export and video media.

```powershell
cargo build --release
cargo run --release               # opens the editor
cargo test                        # effect/preset/share parser tests
```

Headless checks used during development:

```powershell
# render one frame of a local preset or a share link
litemotion.exe --render <preset.xml|share-url> out.png
# render the whole timeline to H.264 60 fps
litemotion.exe --video  <preset.xml|share-url> out.mp4
```

On Windows the GNU toolchain used here also needs a MinGW linker on `PATH`
(see `docs/REVERSE_ENGINEERING.md`).

## What it does

- **Share links** — `alightcreative.com/am/share/u/…/p/…` (and short
  `alight.link` redirects) are downloaded from Firebase Storage, unzipped, and
  cached in `%TEMP%\litemotion`. The scene XML and its media files are loaded
  automatically.
- **Preset timeline** — parses `<shape>`, `<text>`, `<embedScene>` groups,
  `transform` location/scale/opacity, keyframes with cubic-bezier easing, solid
  / gradient / image / video fills, and per-layer effect chains.
- **Groups** — embedded scenes are flattened with their animated transform and
  opacity composed into their children.
- **Media** — images are decoded directly; videos show their first frame
  (decoded with `ffmpeg`).
- **GPU effects** — 300+ plaintext effect definitions from the APK compile to
  GLSL 3.30 and run as multi-pass ping-pong shader chains.
- **Export** — PNG frame at the preset's export resolution, or MP4 at 60 fps
  (raw RGBA piped to `ffmpeg`, libx264 CRF 18).

## What is not done yet

- **Text layers are parsed but not drawn** — no font rasterization yet.
- **Group-level effects are skipped** (child layer effects still run), so
  group blur/warp looks simpler than the phone.
- **Video media is a still first frame**, not time-mapped playback.
- **No audio** in exported MP4.
- **510 effects are encrypted** in the APK (magic `dc c5 a1 02`) and cannot be
  loaded; 7 vertex-shader effects (`s3d-*`) and 46 shaderless transform effects
  (`spin`, `shake`, `timecode`) are skipped.
- Shape primitives are approximated (rect, circle, round-rect, plus); paths
  render as their bounding rectangle.

The full editor parity implied by "same functions" is a large, ongoing port;
this repo is the working preset renderer.
