# Reverse-engineering notes

Source artifact: `../Ultra Motion 8.0.1(0).apk` (294,608,392 bytes).

## Identity

- Package family: `com.alightcreative.*`, host `alight.to`.
- Entry point: `.activities.main.MainActivity`, version `8.0.1`.
- It is **not** a Rust app. 32 native libs and 10 dex files were scanned for
  `rustc` / `cargo` / panic markers — none. The app is Kotlin/Java on the JVM
  plus:

  | Component | Evidence |
  |-----------|----------|
  | JavaScript/V8 runtime | `libjavet-v8-android.v.4.1.4.so` (33.7 MB) |
  | Native protection | `libpairipcore.so` (66.2 MB, Play Integrity) |
  | Rendering | GLSL assets in `assets/shaders/*.frag|.vert` |

## Asset inventory

- `assets/effects/`: 845 `.xml` effect definitions.
  - 301 plaintext (parseable XML).
  - 510 encrypted, magic `dc c5 a1 02`, high entropy after the header.
- `assets/effects/thumb/`: 1100 `.webp` previews.
- `assets/effects/resource|textures/`: `.webp` textures sampled by effects.
- `assets/shaders/`: 26 base shaders (`tex2d`, `solid`, gradients, ...).
- `assets/data/um_oracle_seed.json` (512 KB), `device_capabilities.csv`.

## Effect format (recovered)

```xml
<effect id="com.alightcreative.effects.bendwarp" name="..." category="distort">
  <params>
    <texture id="inputImg" srcType="content" />   <!-- content|comp|buffer|image -->
    <spinner id="amount" default="0" min="-180" max="180" .../>
    <selector id="originType" default="3" style="radio">
      <choice value="0" label="..."/>
    </selector>
    <color id="..." default="#RRGGBBAA" />
    <point|xyz|hue-disc|orient ... />
  </params>
  <passes>
    <pass target="hblur"/>   <!-- render to <texture id="hblur" srcType="buffer"/> -->
    <pass/>                  <!-- final pass -->
  </passes>
  <shader type="fragment"><![CDATA[ ... GLSL ES 1.00 ... ]]></shader>
</effect>
```

### Shader ABI

The host injects a prelude and rewrites texture access:

- Uniforms: `acScreenNorm`, `acScreenSize`, `acLayer*`, `acLayerToScreen`,
  `acScreenToLayer`, `acLTS`, `acTime`, `acPass`, `acProjectSize`,
  `acPreviewSize`, `acShowGuides`.
- `<id>.texture` → `sampler2D <id>_tex`, `<id>.size` → `vec2 <id>_size`.
- Helpers: `texture2DCv`, `texture2DCvCv`, `getTexSize`.
- Each effect `<param id>` becomes a uniform of its widget type.

`src/effect.rs` parses this into `Effect`; `src/gpu.rs` compiles it as GLSL 3.30
(`#define gl_FragColor FragColor`, `#define acScreenNorm vUV`) and runs the pass
chain on the GPU.

## Statistics from the plaintext set

- Fragment-only, no script/passes: ~205 effects (core renderer target).
- `<passes>` multi-pass: 49.
- `<script>`: 43–44.
- Vertex shader (`s3d-*`): 7.
- No fragment shader (transform-only): 46.

## Share packages

Share links resolve to a ZIP on Firebase Storage:

```
https://firebasestorage.googleapis.com/v0/b/alight-creative.appspot.com/o/
  share%2Fu%2F{USER}%2Fp%2F{PACKAGE}%2Fprojectfiles.zip?alt=media
```

The ZIP contains the project XML (largest `.xml`) plus one file per media item.
Media are referenced from layers as `fillImage` / `fillVideo` with values that
match the `<media uri=…>` entry. `embedScene` elements contain a nested
`<scene>` with its own coordinate space; their `location` places the nested
scene centre in the parent and their effects apply to the whole group.

`src/share.rs` downloads and unpacks this format; `src/preset.rs` flattens
embedded scenes with composed transforms.

## Toolchain used on Windows

Rust `1.100.1` with the `stable-x86_64-pc-windows-gnu` toolchain, plus MinGW
(`gcc 16.2.0`, WinLibs UCRT) on `PATH` so the linker is found:

```powershell
$env:Path = "$env:USERPROFILE\.cargo\bin;<mingw64>\bin;$env:Path"
cargo build
```

## Open problems

- Decrypting the 510 encrypted XMLs (header `dc c5 a1 02`); requires the app's
  key/algorithm, guarded by `libpairipcore.so`.
- Reconstructing `<script>` semantics and vertex-shader (3D) effects.
- Transform/keyframe model for the 46 shaderless effects.
