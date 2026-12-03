# Vendored gpui-flow

Source: https://github.com/pacifio/gpui-flow
Revision: cfa578758ee251657f15f281d893a08b85aedbff
License: MIT, retained in `LICENSE`.

Vendored because upstream uses moving Zed Git GPUI, while GPUI Kit 0.9.1 requires exactly `gpui-pre = 0.3.12`. This copy uses the same engine as Kit, avoiding incompatible GPUI entity/element types.

Integration changes:
- Cargo dependency pinned to `gpui-pre = 0.3.12`; examples/dev dependencies omitted.
- Updated the renamed GPUI scroll handler to `on_scroll`; gesture behavior is unchanged.
- Native application owns graph/parameter history; removed canvas-only undo/redo key handlers that would lose node parameters.
- Fixed the unused default-renderer callback so dark node labels remain readable.
- Added embedded-canvas origin to handle/edge coordinates and zoom/selection calculations.
- Separated multiple ports on the same node side; painting and hit testing share handle-center calculation.
- Added world-scale node corners, fixed-width selection borders, typed socket rings, and an exact snapped-socket highlight. Cross-grid lines stay uniform under subpixel pan.
- Removed duplicate dead handle-center helper; rustfmt applied.

RawWeave enables external edits: the widget emits completed node moves and connection requests rather than mutating its own graph history. Pointer selection distinguishes replacement from additive gestures. Rendering and edge hit testing use the measured embedded canvas; Fit can go below the manual zoom floor. The embedding/port regression is in `tests/embedded.rs`.
