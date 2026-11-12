# Step 03 — RAW Photography Foundation

## Objective

Make the application a genuine RAW processing environment while keeping RAW stages compatible with the generic graph architecture.

## RAW Decoder Abstraction

Create a decoder interface so the project is not permanently tied to one library.

### Implemented decoder

The default `FlashRawDecoder` uses [FlashRaw 0.1.1](https://github.com/ybouane/flashraw).
RAW nodes and the native desktop share this sensor-only adapter. The old
`RawlerDecoder`, `RawloaderDecoder`, `RawLoaderDecoder`, and `RawloaderAdapter`
names remain source-compatible aliases; persisted node identifiers and frame
schemas are unchanged. The rawler and rawloader dependencies and fallback are removed.

FlashRaw returns unnormalized `RawF32` sensor samples, preserving the decoded
sensor scale and floating-point negatives/highlights rather than quantizing float RAWs.
DNG opcode application is disabled, and corruption handling is strict: broken
sensor data fails instead of being silently zero-filled. Demosaic, black-level
subtraction, white balance, and color development remain graph operations.
The build enables parallel CPU/SIMD decoding, not FlashRaw GPU development,
ICC processing, or preview substitution for unsupported sensor codecs.

Encoded-size and existing container-header limits remain enforced. File reads
are bounded even if the file grows after inspection. FlashRaw's metadata-only
`frame_info` validates actual sensor dimensions/components before pixel
decompression, including CR3 and TIFFs whose primary EXIF describes a preview.
Decode options also receive explicit sample/dimension limits, and decoded
buffers are validated again. The vendor parser is not a sandbox: these limits
do not bound every metadata allocation.

Unsupported non-mosaic/extra-channel sensors return typed errors. Repeating
black levels tile over the CFA and are averaged into the existing RGB channel
schema (including both green sites). Per-row/column black deltas are rejected
because the current frame schema cannot represent them. Spatially varying
correction and sensor active-area cropping are not newly implemented.
Camera matrices use supplied D65 calibration, or a deterministically selected
supplied illuminant; none are fabricated. Camera dimensions describe the sensor,
not an embedded preview.

Regression coverage includes synthetic integer/float DNG sensor values, strict
truncation rejection, resource limits, CFA alignment/black-level repeats, plus
seven licensed camera files: Nikon D70s NEF, Sony ILCE-7S ARW, legacy Fuji S5000
RAF, X-T4 lossless X-Trans RAF, EOS Kiss F CR2, and EOS-1D X Mark III CR3 RAW/C-RAW.
This establishes those specific fixtures, not camera-wide compatibility. Run:

```sh
python3 scripts/validate_image_dataset.py
cargo test --locked -p rawweave-raw --all-targets
cargo test --locked --workspace --all-targets --all-features
cargo test --locked --manifest-path apps/desktop-gpui/Cargo.toml --workspace
```

**Licensing:** FlashRaw is dual-licensed MIT OR Apache-2.0. See its
[license files](https://github.com/ybouane/flashraw).
Decoder/session tests do not establish native GPU pixels, native file portals,
image-quality equivalence, or performance improvements.

The decoder should expose:

```text
sensor dimensions
mosaic data
black/white levels
CFA layout
camera metadata
embedded preview
camera matrices/profiles where available
EXIF
```

## Scene-linear interoperability (implemented)

Exposure, Local Exposure, Blur, Resize, Color Matrix, Levels, Curves, Invert, and
Output expose optional `scene` input/output ports of type `color.SceneLinearRGB`,
alongside existing `image` ports. All pro-tools operations and aliases also accept
scene RGB, including detail/optical/color/film filters and analysis. Detail
Separation produces `base_scene` and `detail_scene`; analysis keeps its existing
scalar/mask outputs. Luminance, Color Qualifier, Painted, Linear Gradient and
Radial Gradient masks accept scene sources and preserve full-image mask bounds. Connect one input family, not both. Only its corresponding output
is produced; scene samples retain their working space, finite validation, negative
values, and highlights above 1. Existing node IDs, versions, image algorithms,
parameter aliases, and saved image connections remain compatible.

```text
RAW Decode → Black Level → White Balance → Demosaic → Camera Transform
→ Exposure (scene → scene) → Display Transform
```

To enter ordinary image-only nodes, use `core.scene-linear-to-image`
(**Scene Linear RGB to Image**), connecting `scene` to its `image` output.
It uses the existing matrix transform to linear sRGB, adds straight alpha 1,
and declares `ColorDomain::LinearSrgb`. There is no gamma encoding or clamping.
Camera-native/custom spaces without a known transform are rejected rather than
mislabeled: connect Camera Transform with its supplied profile first.

Scene values currently have no regional origin. Scene processing therefore retains
the whole raster even when evaluation requests a region; the existing Image paths
remain region-aware. Sampling metadata survives pointwise operations, Blur, and
Output. Local Exposure samples masks in full-image coordinates on the preview grid.
Blur radius is in raster pixels. Resize uses the existing nearest-neighbor policy
and creates a new full-size coordinate grid, clearing prior sampling metadata.
The conversion node requests full-frame, mip-invariant upstream evaluation and
rejects directly supplied sampled previews so full-size geometry is not lost.
Its full-resolution conversion can be more expensive than the typed RAW preview path.

Color Matrix uses real CPU evaluation for scene RGB and rejects alpha-row edits
because the scene type has no alpha channel. Its existing RGBA GPU path is unchanged.
Levels and Curves extend their gamma response with signed powers and no 0–1
clamp on scene inputs; Invert uses reference-white subtraction (`1 - RGB`).
Their Image formulas are unchanged. Pro LUT/Film Curve extrapolate endpoint
slopes for out-of-domain scene samples; tone mapping uses signed analytic curves
without a hard display clamp. See `STEP_14_PRO_TOOLS.md` for exact boundaries.

Crop remains image-only because scene RGB cannot preserve its global crop origin.
ImageSet members and AI/provider/external-host payloads remain Image-typed: their
existing storage/normalized-RGB/provider contracts are not scene-linear contracts.
Sensor mosaics still require dedicated RAW stages. Luma-based scene operations
use known working-space Y weights and reject camera-native/custom spaces without
a known transform; geometry and channelwise operations need no guessed primaries.

Regression coverage includes unbounded linear values, working spaces, sampling,
full-origin masks, control errors, alpha-loss rejection, ordinary Image behavior,
RAW scene processing/workflow round trips, full-resolution conversion under mip
requests, and repeat cache reuse with alternative typed outputs.

## Core Data Types

Add:

```text
raw.Mosaic
raw.CameraProfile
raw.LensProfile
color.SceneLinearRGB
color.DisplayRGB
```

## Color Foundation

Introduce:

- explicit working-space metadata;
- scene-linear float representation;
- display-transform abstraction;
- OCIO integration foundation;
- ICC/LittleCMS compatibility boundary where required.

Do not bury all color conversion inside the viewer.

## RAW Nodes

Prefer nodes/node packs for:

- RAW Decode;
- Black Level;
- White Balance;
- Highlight Reconstruction;
- Demosaic;
- Camera Transform;
- Lens Correction;
- Display Transform.

A convenience `RAW Develop` subgraph may wrap these later.

## Metadata

Expose EXIF and RAW metadata as structured graph data even before logic nodes arrive.

Minimum metadata:

```text
camera
lens
ISO
aperture
shutter
focal length
capture time
orientation
dimensions
```

## Acceptance Criteria

- supported RAW input loads through the graph;
- scene-linear processing survives exposure changes without premature clipping;
- RAW stages can be individually represented in the graph;
- RAW output can be displayed correctly through a display transform;
- EXIF metadata is available to later logic nodes;
- ordinary JPEG/PNG input remains supported through separate input nodes.

## Tests

Use a small curated RAW corpus covering:

- Bayer;
- multiple camera vendors;
- different bit depths;
- orientation;
- highlight clipping;
- unusual black levels.

Tests:

- metadata extraction;
- decode determinism;
- white-balance application;
- demosaic dimensions;
- color transform sanity;
- workflow save/reload with RAW-specific nodes.

## Exit Deliverable

A usable but basic RAW workflow that validates the graph-first processing model on real camera data.

## Current RAW development behavior

Older saved workflows render unchanged. Each improvement below is opt-in through a new
edge or a parameter whose default reproduces the earlier result; only the default RAW
graph built by Open Image enables it.

### White balance

The decoder records the file's as-shot multipliers (`RawFrame::as_shot_white_balance`,
`[R, G, B]` with G = 1). Pre-balanced samples (Nikon sNEF, Sony lossless YCbCr) record
unit multipliers so they are not balanced twice. White Balance has an optional `frame`
input: when connected, the as-shot multipliers are the starting point and the manual
gains multiply them; otherwise the gains apply alone, as before. `temperature` and
`tint` are relative shifts in stops (±2), not Kelvin: warm scales red by 2^t and blue
by 2^−t, and positive tint scales green by 2^−tint.

Camera Transform's `white_balanced` flag scales the inverse camera matrix by the
camera's own response to D65, so a balanced neutral maps to white at unchanged
exposure. Without it (legacy default), the plain inverse matrix acts as a fixed D65
balance. Measured against the embedded camera JPEGs in the licensed corpus (mean
linear R/G, B/G): Canon CR2 1.91/0.83 versus 1.85/0.78 now, 2.87/0.46 before; Sony
ARW 1.00/0.96 versus 1.03/0.96 now, 0.96/1.08 before. Kelvin presets and a neutral
picker are not implemented.

### Ordinary images on the scene path

`core.image-to-scene` converts an ordinary image to scene-linear RGB (sRGB/P3 transfer
decoded, linear passed through, unknown encodings refused, alpha dropped), so JPEG and
RAW grades use the same scene-socket nodes. Default graphs are not unified: source
attachment classifies a workflow as RAW when it contains any `raw.*` node, batch output
selection reads Image outputs, and the conversion pair requests full-resolution input.
A shared mixed-folder workflow needs a source-agnostic develop entry point first.

### Highlights and display tone

Mosaics carry per-channel clip levels at runtime (not serialized into workflows):
Black Level sets `[1, 1, 1]` after normalizing to the white level, and White Balance
scales them by its gains. Highlight Reconstruction's `method` is `compress` (legacy soft
knee, identity at its defaults) or `reconstruct`: a site at or above `threshold` × its
clip level is raised toward the mean of unclipped other-channel samples in its 5×5
neighborhood, or to the brightest neighbor when every neighbor is clipped, so fully
blown areas become white instead of magenta. Values are never lowered or clamped.
It does not recover hue where the other channels are clipped too (warm highlights
with red and green both blown), and it is not an inpainting/ratio-propagation method.

Display Transform's `tone` is `none` (legacy clip at display white) or `filmic`: the
ACES fitted curve (shared with `pro.tone-map` through `rawweave_color::aces_filmic`),
prescaled so 18% grey maps to itself; 4× scene white displays at 0.95 and white is
reached near 9.7×. The default RAW graph uses `reconstruct` and `filmic`.

Measured on the licensed corpus (release build, full resolution, same host): among
pixels whose green channel reached its clip after demosaic, the share with a magenta
cast (red and blue >15% above green) fell from 7% to 3% on the Canon CR2 (32.8k such
pixels); the Nikon NEF sample (~340 pixels) did not change measurably. The other files
in the corpus have almost no clipped sites. Reconstruction added roughly 2–25 ms to
decode + Highlight Reconstruction (75–445 ms total). These are smoke measurements,
not camera-wide claims.

### Demosaic and scene crop

Demosaic's `algorithm` is `bilinear` (legacy) or `malvar` (Malvar–He–Cutler
gradient-corrected linear interpolation). Malvar applies to Bayer sites at least two
pixels from the border; the border and X-Trans/other CFAs keep the existing
interpolation. On a synthetic neutral texture it more than halves the squared error
of bilinear. Release timing on the corpus (best of 3, same host, demosaic only):
Canon CR3 20 MP 208 → 232 ms full resolution, 27.5 → 28.8 ms at mip 2; Sony ARW
54 → 60 ms. The default RAW graph uses `malvar`. No X-Trans-specific (Markesteijn)
or AHD/AMaZE-class algorithm is implemented.

Crop accepts `scene` as well as `image`. Coordinates stay in full-resolution pixels;
a sampled preview is cropped on its own grid (nearest preview sample) and keeps its
mip, and the result is a new whole frame.
