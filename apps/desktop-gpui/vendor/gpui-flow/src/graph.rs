use std::collections::{HashMap, HashSet};

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::edges;
use crate::store::FlowState;
use crate::types::*;

type NodeRendererFn = Box<dyn Fn(&FlowNode, &mut Window, &mut App) -> AnyElement>;
type WireActionRenderer = Box<dyn Fn(&FlowEdge, &mut App) -> AnyElement>;
const WIRE_ACTION_HALF: f32 = 12.0;

struct HoveredWire {
    edge: FlowEdge,
    viewport: Viewport,
}

impl HoveredWire {
    fn matches(&self, edge: &FlowEdge) -> bool {
        self.edge.id == edge.id
            && self.edge.source == edge.source
            && self.edge.target == edge.target
            && self.edge.source_handle == edge.source_handle
            && self.edge.target_handle == edge.target_handle
    }
}

/// Completed gestures for an application that owns its graph and undo history.
pub enum FlowEdit {
    Connect(Connection),
    MoveNodes(Vec<(NodeId, FlowPoint)>),
}

impl EventEmitter<FlowEdit> for FlowGraph {}

/// The top-level flow graph component.
///
/// Renders nodes as positioned divs and edges via a canvas paint layer.
pub struct FlowGraph {
    state: Entity<FlowState>,
    focus_handle: FocusHandle,
    node_renderers: HashMap<SharedString, NodeRendererFn>,
    default_renderer: Option<NodeRendererFn>,
    wire_action_renderer: Option<WireActionRenderer>,
    hovered_wire: Option<HoveredWire>,
    /// Called when a new connection is completed.
    on_connect: Option<Box<dyn Fn(&Connection, &mut FlowState)>>,
    /// Custom validation for connections. Return false to reject.
    is_valid_connection: Option<Box<dyn Fn(&Connection, &FlowState) -> bool>>,
    /// Whether to show the default node wrapper chrome (bg, border, shadow, padding).
    show_node_chrome: bool,
    /// Background color for the canvas (default: 0xf8f8f8).
    bg_color: u32,
    /// Dot grid color (default: 0xd4d4d4).
    grid_color: u32,
    /// Spacing between grid lines in world coordinates.
    grid_gap: f32,
    /// Background pattern style.
    bg_pattern: BackgroundPattern,
    /// Node wrapper background color.
    node_bg_color: u32,
    /// Node wrapper border color.
    node_border_color: u32,
    /// Node wrapper corner radius in world coordinates.
    node_corner_radius: f32,
    /// Ring drawn on a selected node.
    selection_color: u32,
    /// Ink for handle labels.
    handle_label_color: u32,
    /// Connection draft line, and the handle a drag would land on.
    target_color: u32,
    /// The handle a drag is currently snapped to.
    target_active_color: u32,
    /// Box-selection marquee.
    marquee_color: u32,
    /// Wire colour when an edge carries no colour of its own.
    edge_color: u32,
    /// Wire colour while an edge is selected.
    edge_selected_color: u32,
    external_edits: bool,
    _state_subscription: Subscription,
}

impl FlowGraph {
    pub fn new(state: Entity<FlowState>, cx: &mut Context<Self>) -> Self {
        let state_subscription = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            state,
            focus_handle: cx.focus_handle(),
            node_renderers: HashMap::new(),
            default_renderer: None,
            on_connect: None,
            wire_action_renderer: None,
            hovered_wire: None,
            is_valid_connection: None,
            show_node_chrome: true,
            bg_color: 0xf8f8f8,
            grid_color: 0xd4d4d4,
            grid_gap: 20.0,
            bg_pattern: BackgroundPattern::Dots,
            node_bg_color: 0xffffff,
            node_border_color: 0xe2e2e2,
            node_corner_radius: 8.0,
            selection_color: 0x3b82f6,
            handle_label_color: 0xe1e5eb,
            target_color: 0x93c5fd,
            target_active_color: 0x3b82f6,
            marquee_color: 0x3b82f6,
            edge_color: 0xb1b1b7,
            edge_selected_color: 0x3b82f6,
            external_edits: false,
            _state_subscription: state_subscription,
        }
    }

    /// Let the embedding application commit graph edits and own undo history.
    pub fn external_edits(mut self) -> Self {
        self.external_edits = true;
        self
    }

    /// Register a renderer for a specific node type.
    pub fn node_renderer(
        mut self,
        node_type: impl Into<SharedString>,
        renderer: impl Fn(&FlowNode, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.node_renderers
            .insert(node_type.into(), Box::new(renderer));
        self
    }

    /// Set the default renderer for nodes without a specific type renderer.
    pub fn default_renderer(
        mut self,
        renderer: impl Fn(&FlowNode, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.default_renderer = Some(Box::new(renderer));
        self
    }

    /// Render a 24 px action centered on the hovered deletable wire.
    pub fn wire_action(
        mut self,
        renderer: impl Fn(&FlowEdge, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.wire_action_renderer = Some(Box::new(renderer));
        self
    }

    /// Set the on_connect callback.
    pub fn on_connect(mut self, callback: impl Fn(&Connection, &mut FlowState) + 'static) -> Self {
        self.on_connect = Some(Box::new(callback));
        self
    }

    /// Hide the default node wrapper chrome (bg, border, shadow, padding).
    pub fn no_node_chrome(mut self) -> Self {
        self.show_node_chrome = false;
        self
    }

    /// Set the canvas background color.
    pub fn bg_color(mut self, color: u32) -> Self {
        self.bg_color = color;
        self
    }

    /// Set the dot grid color.
    pub fn grid_color(mut self, color: u32) -> Self {
        self.grid_color = color;
        self
    }

    /// Set the grid spacing in world coordinates.
    pub fn grid_gap(mut self, gap: f32) -> Self {
        self.grid_gap = gap.max(2.0);
        self
    }

    /// Set the node wrapper background color.
    pub fn node_bg_color(mut self, color: u32) -> Self {
        self.node_bg_color = color;
        self
    }

    /// Set the node wrapper border color.
    pub fn node_border_color(mut self, color: u32) -> Self {
        self.node_border_color = color;
        self
    }

    /// Set the node wrapper corner radius in world coordinates.
    pub fn node_corner_radius(mut self, radius: f32) -> Self {
        self.node_corner_radius = radius;
        self
    }

    /// Set the ring drawn on a selected node.
    pub fn selection_color(mut self, color: u32) -> Self {
        self.selection_color = color;
        self
    }

    /// Set the ink used for handle labels.
    pub fn handle_label_color(mut self, color: u32) -> Self {
        self.handle_label_color = color;
        self
    }

    /// Set the drop-target and draft-line colour.
    pub fn target_color(mut self, color: u32) -> Self {
        self.target_color = color;
        self
    }

    /// Set the colour of the handle a drag is snapped to.
    pub fn target_active_color(mut self, color: u32) -> Self {
        self.target_active_color = color;
        self
    }

    /// Set the box-selection marquee colour.
    pub fn marquee_color(mut self, color: u32) -> Self {
        self.marquee_color = color;
        self
    }

    /// Set the default and selected wire colours.
    pub fn edge_colors(mut self, default: u32, selected: u32) -> Self {
        self.edge_color = default;
        self.edge_selected_color = selected;
        self
    }

    /// Set the background pattern (Dots, Lines, Cross).
    pub fn bg_pattern(mut self, pattern: BackgroundPattern) -> Self {
        self.bg_pattern = pattern;
        self
    }

    /// Set custom connection validation.
    pub fn validate_connection(
        mut self,
        validator: impl Fn(&Connection, &FlowState) -> bool + 'static,
    ) -> Self {
        self.is_valid_connection = Some(Box::new(validator));
        self
    }

    /// Render a single node using the appropriate renderer.
    fn render_node(
        &self,
        node: &FlowNode,
        viewport: &Viewport,
        snap_target: Option<&SnapTarget>,
        entity_id: EntityId,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        if node.hidden {
            return div().into_any_element();
        }

        let (screen_x, screen_y) = viewport.flow_to_screen(node.position);

        // Choose renderer
        let content = if let Some(node_type) = &node.node_type {
            if let Some(renderer) = self.node_renderers.get(node_type) {
                renderer(node, window, cx)
            } else {
                self.render_default_node(node, viewport.zoom, window, cx)
            }
        } else {
            self.render_default_node(node, viewport.zoom, window, cx)
        };

        let node_id = node.id.clone();
        let state = self.state.clone();
        let selected = node.selected;
        let dragging = node.dragging;
        let show_chrome = self.show_node_chrome;
        let node_bg = self.node_bg_color;
        let node_border = self.node_border_color;
        let element_id: ElementId = ElementId::Name(node.id.clone());

        // Handles stay on the wrapper so hit targets and wire anchors share its geometry.
        let handle_elements = if !node.handles.is_empty() {
            Self::render_handles(
                &node.handles,
                &node.id,
                &state,
                snap_target,
                node_bg,
                node_border,
                viewport.zoom,
                entity_id,
                self.handle_label_color,
                self.target_active_color,
                &self.focus_handle,
            )
        } else {
            Vec::new()
        };

        // Capture the wrapper in prepaint, before the edge layer reads its size.
        let measure_state = self.state.clone();
        let measure_node_id = node.id.clone();
        let prev_w = node.measured_width;
        let prev_h = node.measured_height;
        let zoom = viewport.zoom;
        let measure_canvas = canvas(
            move |bounds, _, cx| {
                // Edges, hit testing and Fit use world dimensions, not scaled pixels.
                let w = bounds.size.width / zoom;
                let h = bounds.size.height / zoom;
                if prev_w != Some(w) || prev_h != Some(h) {
                    measure_state.update(cx, |state, _| {
                        if let Some(node) = state.get_node_mut(&measure_node_id) {
                            node.measured_width = Some(w);
                            node.measured_height = Some(h);
                        }
                    });
                }
            },
            |_, _, _, _| {},
        )
        .size_full()
        .absolute();

        div()
            .id(element_id)
            .absolute()
            .left(px(screen_x))
            .top(px(screen_y))
            .when(show_chrome || selected, |el| {
                el.border(px(zoom)).border_color(gpui::rgb(if selected {
                    self.selection_color
                } else {
                    node_border
                }))
            })
            // Node box styling on the wrapper so handles align to visual edges
            .when(show_chrome, |el: Stateful<Div>| {
                el.bg(gpui::rgb(node_bg))
                    .rounded(px(self.node_corner_radius * zoom))
                    .shadow_sm()
                    .px(px(16.0 * zoom))
                    .py(px(8.0 * zoom))
            })
            .cursor(if dragging {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            })
            .on_mouse_down(MouseButton::Left, {
                let node_id = node_id.clone();
                let state = state.clone();
                let focus = self.focus_handle.clone();
                let external_edits = self.external_edits;
                move |event, window, cx| {
                    cx.stop_propagation();
                    window.focus(&focus, cx);
                    let additive = event.modifiers.platform
                        || event.modifiers.control
                        || event.modifiers.shift;
                    let mouse = (event.position.x.as_f32(), event.position.y.as_f32());
                    state.update(cx, |state, _| {
                        if state.connecting.is_some() || state.drag_state.is_some() {
                            return;
                        }
                        // Preserve a selected group if this becomes a drag.
                        // A click still replaces the selection on release.
                        let select_on_click = !additive
                            && state
                                .get_node(&node_id)
                                .is_some_and(|node| node.selected && node.draggable);
                        if !select_on_click && !state.select_node(node_id.as_ref(), additive) {
                            if !additive {
                                state.clear_selection();
                            }
                            return;
                        }
                        if state.get_node(&node_id).is_some_and(|node| node.selected) {
                            let max_z = state.nodes.iter().map(|n| n.z_index).max().unwrap_or(0);
                            if let Some(node) = state.get_node_mut(&node_id) {
                                node.z_index = max_z.saturating_add(1);
                            }
                        }
                        if !external_edits
                            && state.get_node(&node_id).is_some_and(|n| n.selected && n.draggable)
                        {
                            state.push_undo();
                        }
                        state.start_node_drag(&node_id, mouse, select_on_click);
                    });
                    cx.notify(entity_id);
                }
            })
            .child(content)
            .child(measure_canvas)
            .children(handle_elements)
            .into_any_element()
    }

    /// Render handle dots for a node.
    #[allow(clippy::too_many_arguments)] // Cohesive per-node render inputs; a struct would only rename them.
    fn render_handles(
        handles: &[HandleDef],
        node_id: &NodeId,
        state: &Entity<FlowState>,
        snap_target: Option<&SnapTarget>,
        default_bg: u32,
        default_border: u32,
        zoom: f32,
        entity_id: EntityId,
        label_color: u32,
        target_active_color: u32,
        focus: &FocusHandle,
    ) -> Vec<AnyElement> {
        let handle_size = 24.0;
        let half = handle_size / 2.0;

        handles
            .iter()
            .enumerate()
            .map(|(i, handle)| {
                let node_id = node_id.clone();
                let handle_id = handle.id.clone();
                let handle_type = handle.handle_type;
                let is_connectable = handle.is_connectable;
                let focus = focus.clone();
                let handle_position = handle.position;
                let state = state.clone();

                let snapped = snap_target.is_some_and(|target| {
                    target.node_id == node_id
                        && target.handle_id == handle_id
                        && target.handle_type == handle_type
                        && target.position == handle_position
                });
                let ring = if snapped {
                    target_active_color
                } else {
                    handle.color.unwrap_or(default_border)
                };
                let fill = if snapped { ring } else { default_bg };
                let dot_size = (10.0 * zoom).clamp(4.0, 10.0) + if snapped { 2.0 } else { 0.0 };

                let dot = div()
                    .w(px(dot_size))
                    .h(px(dot_size))
                    .rounded_full()
                    .bg(gpui::rgb(fill))
                    .border_1()
                    .border_color(gpui::rgb(ring))
                    .cursor(CursorStyle::Crosshair)
                    .flex_shrink_0();

                let container = div()
                    .id(ElementId::Integer(i as u64))
                    .absolute()
                    .flex()
                    .items_center()
                    .justify_center()
                    // A socket can overlap another node's body. Claim its
                    // press before body handlers begin selecting or dragging.
                    .capture_any_mouse_down({
                        let state = state.clone();
                        let node_id = node_id.clone();
                        let handle_id = handle_id.clone();
                        move |event, window, cx| {
                            if event.button != MouseButton::Left || !is_connectable {
                                return;
                            }
                            cx.stop_propagation();
                            window.focus(&focus, cx);
                            let mouse_pos = event.position;
                            state.update(cx, |state, _| {
                                if state.drag_state.is_some() {
                                    return;
                                }
                                // Find handle center for the from_point
                                let from_point = state
                                    .find_handle_center(&node_id, &handle_id, handle_position)
                                    .unwrap_or((mouse_pos.x.as_f32(), mouse_pos.y.as_f32()));

                                state.connecting = Some(ConnectionDraft {
                                    from_node: node_id.clone(),
                                    from_handle: handle_id.clone(),
                                    from_type: handle_type,
                                    from_position: handle_position,
                                    from_point,
                                    to_point: (mouse_pos.x.as_f32(), mouse_pos.y.as_f32()),
                                    snap_target: None,
                                });
                            });
                            cx.notify(entity_id);
                        }
                    });

                // Fixed-offset sockets need no sibling lookup.
                let fraction = if handle.offset.is_none() {
                    let mut side_count = 0;
                    let mut side_index = None;
                    for sibling in handles.iter().filter(|h| h.position == handle.position) {
                        if sibling.id == handle.id {
                            side_index.get_or_insert(side_count);
                        }
                        side_count += 1;
                    }
                    (side_index.unwrap_or(0) + 1) as f32 / (side_count + 1) as f32
                } else {
                    0.0
                };
                let container = container.w(px(handle_size)).h(px(handle_size));
                let container = match handle.position {
                    HandlePosition::Left => container
                        .left(px(-half))
                        .top(relative(fraction))
                        .mt(px(-half)),
                    HandlePosition::Right => container
                        .right(px(-half))
                        .top(relative(fraction))
                        .mt(px(-half)),
                    HandlePosition::Top => container
                        .top(px(-half))
                        .left(relative(fraction))
                        .ml(px(-half)),
                    HandlePosition::Bottom => container
                        .bottom(px(-half))
                        .left(relative(fraction))
                        .ml(px(-half)),
                };

                container
                    .when_some(handle.offset, |el, offset| match handle.position {
                        HandlePosition::Left | HandlePosition::Right => el.top(px(offset * zoom)),
                        _ => el.left(px(offset * zoom)),
                    })
                    .child(dot)
                    .when_some(
                        handle.label.as_ref().filter(|_| zoom >= 0.65),
                        |el, label| {
                            el.child(
                                div()
                                    .absolute()
                                    .text_size(px(9.0 * zoom))
                                    .text_color(gpui::rgb(label_color))
                                    .font_family("Martian Mono")
                                    .w(px(144.0 * zoom))
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .when(handle.position == HandlePosition::Left, |el| {
                                        el.left(px(half + 12.0 * zoom))
                                    })
                                    .when(handle.position == HandlePosition::Right, |el| {
                                        el.right(px(half + 12.0 * zoom)).text_right()
                                    })
                                    .child(label.clone()),
                            )
                        },
                    )
                    .into_any_element()
            })
            .collect()
    }

    /// Default node rendering — just the label content (styling is on the wrapper).
    fn render_default_node(
        &self,
        node: &FlowNode,
        zoom: f32,
        _window: &mut Window,
        _cx: &mut App,
    ) -> AnyElement {
        if let Some(renderer) = &self.default_renderer {
            return renderer(node, _window, _cx);
        }
        div()
            .min_w(px(80.0 * zoom))
            .text_size(px(14.0 * zoom))
            .text_color(gpui::rgb(0x1a1a1a))
            .child(if node.label.is_empty() {
                node.id.to_string()
            } else {
                node.label.to_string()
            })
            .into_any_element()
    }

    /// Paint the background dot grid.
    fn paint_grid(
        bounds: &Bounds<Pixels>,
        viewport: &Viewport,
        grid_color: u32,
        grid_gap: f32,
        pattern: BackgroundPattern,
        window: &mut Window,
    ) {
        let color = gpui::rgb(grid_color);
        let mut spacing = grid_gap * viewport.zoom;

        if spacing < 5.0 {
            return;
        }

        if pattern == BackgroundPattern::Cross && spacing < 12.0 {
            spacing *= 2.0;
        }
        let start_x = viewport.x.rem_euclid(spacing);
        let start_y = viewport.y.rem_euclid(spacing);
        let bw = bounds.size.width.as_f32();
        let bh = bounds.size.height.as_f32();
        let ox = bounds.origin.x;
        let oy = bounds.origin.y;

        match pattern {
            BackgroundPattern::Dots => {
                let dot_size = px(1.5 * viewport.zoom.min(1.0));
                let mut x = start_x;
                while x < bw {
                    let mut y = start_y;
                    while y < bh {
                        let dot_bounds = Bounds::new(
                            Point::new(ox + px(x) - dot_size / 2.0, oy + px(y) - dot_size / 2.0),
                            Size {
                                width: dot_size,
                                height: dot_size,
                            },
                        );
                        window.paint_quad(gpui::fill(dot_bounds, color));
                        y += spacing;
                    }
                    x += spacing;
                }
            }
            BackgroundPattern::Lines => {
                let line_w = px(0.5);
                let mut x = start_x;
                while x < bw {
                    let line = Bounds::new(
                        Point::new(ox + px(x), oy),
                        Size {
                            width: line_w,
                            height: bounds.size.height,
                        },
                    );
                    window.paint_quad(gpui::fill(line, color));
                    x += spacing;
                }
            }
            BackgroundPattern::Cross => {
                // Half-width quads can disappear when GPUI snaps them to pixels.
                let line_w = px(1.0);
                let color = color.opacity(0.45);
                // Vertical lines
                let mut x = start_x;
                while x < bw {
                    let line = Bounds::new(
                        Point::new(ox + px(x), oy),
                        Size {
                            width: line_w,
                            height: bounds.size.height,
                        },
                    );
                    window.paint_quad(gpui::fill(line, color));
                    x += spacing;
                }
                // Horizontal lines
                let mut y = start_y;
                while y < bh {
                    let line = Bounds::new(
                        Point::new(ox, oy + px(y)),
                        Size {
                            width: bounds.size.width,
                            height: line_w,
                        },
                    );
                    window.paint_quad(gpui::fill(line, color));
                    y += spacing;
                }
            }
        }
    }

    /// Paint a selection box rectangle.
    fn paint_selection_box(sel: &SelectionBox, color: u32, window: &mut Window) {
        let x = sel.start.0.min(sel.current.0);
        let y = sel.start.1.min(sel.current.1);
        let w = (sel.start.0 - sel.current.0).abs();
        let h = (sel.start.1 - sel.current.1).abs();

        if w < 1.0 || h < 1.0 {
            return;
        }

        let bounds = Bounds::new(
            Point::new(px(x), px(y)),
            Size {
                width: px(w),
                height: px(h),
            },
        );

        // A wash of the marquee colour, with a solid hairline edge.
        window.paint_quad(fill(bounds, gpui::rgba((color << 8) | 0x18)));

        let border_color: Background = gpui::rgb(color).into();
        // Top
        let top = Bounds::new(
            Point::new(px(x), px(y)),
            Size {
                width: px(w),
                height: px(1.0),
            },
        );
        window.paint_quad(fill(top, border_color.clone()));
        // Bottom
        let bottom = Bounds::new(
            Point::new(px(x), px(y + h - 1.0)),
            Size {
                width: px(w),
                height: px(1.0),
            },
        );
        window.paint_quad(fill(bottom, border_color.clone()));
        // Left
        let left = Bounds::new(
            Point::new(px(x), px(y)),
            Size {
                width: px(1.0),
                height: px(h),
            },
        );
        window.paint_quad(fill(left, border_color.clone()));
        // Right
        let right = Bounds::new(
            Point::new(px(x + w - 1.0), px(y)),
            Size {
                width: px(1.0),
                height: px(h),
            },
        );
        window.paint_quad(fill(right, border_color));
    }

    /// Paint a draft connection line from handle to mouse cursor.
    fn paint_connection_draft(draft: &ConnectionDraft, window: &mut Window) {
        let color: Background = gpui::rgba(0x3b82f680).into();
        let (sx, sy) = draft.from_point;
        let (tx, ty) = draft.to_point;

        let mut builder = PathBuilder::stroke(px(2.0));
        builder.move_to(Point::new(px(sx), px(sy)));

        // Simple bezier toward cursor
        let dx = (tx - sx).abs() * 0.5;
        let (cx1, cy1, cx2, cy2) = match draft.from_position {
            HandlePosition::Right => (sx + dx, sy, tx - dx, ty),
            HandlePosition::Left => (sx - dx, sy, tx + dx, ty),
            HandlePosition::Bottom => (sx, sy + dx, tx, ty - dx),
            HandlePosition::Top => (sx, sy - dx, tx, ty + dx),
        };

        builder.cubic_bezier_to(
            Point::new(px(tx), px(ty)),
            Point::new(px(cx1), px(cy1)),
            Point::new(px(cx2), px(cy2)),
        );

        if let Ok(path) = builder.build() {
            window.paint_path(path, color);
        }
    }

    fn node_is_visible(node: &FlowNode, viewport: Viewport, canvas: Size<Pixels>) -> bool {
        // The unscaled allowance covers socket hit areas and the wrapper shadow.
        let margin = 16.0;
        let (x, y) = viewport.flow_to_screen(node.position);
        let width = node.measured_width.map_or(150.0, |p| p.as_f32()) * viewport.zoom;
        let height = node.measured_height.map_or(50.0, |p| p.as_f32()) * viewport.zoom;
        x + width >= -margin
            && y + height >= -margin
            && x <= canvas.width.as_f32() + margin
            && y <= canvas.height.as_f32() + margin
    }

    fn release_pointer(
        state: &Entity<FlowState>,
        flow: &WeakEntity<Self>,
        event: &MouseUpEvent,
        inside: bool,
        external_edits: bool,
        cx: &mut App,
    ) {
        let mouse = (event.position.x.as_f32(), event.position.y.as_f32());
        let (redraw, edit) = state.update(cx, |state, _| {
            if state.selection_box.is_some() {
                state.update_marquee(mouse);
                state.finish_marquee();
                return (true, None);
            }
            if let Some(draft) = state.connecting.take() {
                // The last move may have been coalesced. Resolve at the
                // actual pointer, but never drop on another dock's canvas.
                let snap = if inside {
                    state.find_snap_target(&draft, mouse.0, mouse.1)
                } else {
                    None
                };
                let Some(snap) = snap else {
                    return (true, None);
                };
                let connection = if draft.from_type == HandleType::Source {
                    Connection {
                        source: draft.from_node,
                        source_handle: draft.from_handle,
                        target: snap.node_id,
                        target_handle: snap.handle_id,
                    }
                } else {
                    Connection {
                        source: snap.node_id,
                        source_handle: snap.handle_id,
                        target: draft.from_node,
                        target_handle: draft.from_handle,
                    }
                };
                if external_edits {
                    return (true, Some(FlowEdit::Connect(connection)));
                }
                state.push_undo();
                let edge_id = format!(
                    "e{}:{:?}-{}:{:?}",
                    connection.source,
                    connection.source_handle,
                    connection.target,
                    connection.target_handle
                );
                state.add_edge_from_connection(&connection, edge_id);
                return (true, None);
            }
            if state.drag_state.is_some() {
                state.update_node_drag(mouse);
                let positions = state.finish_node_drag();
                let edit = (external_edits && !positions.is_empty())
                    .then_some(FlowEdit::MoveNodes(positions));
                return (true, edit);
            }
            if let Some(pan) = state.pan_drag.take() {
                if mouse != pan.start_mouse {
                    state.viewport.x = pan.start_viewport.0 + (mouse.0 - pan.start_mouse.0);
                    state.viewport.y = pan.start_viewport.1 + (mouse.1 - pan.start_mouse.1);
                }
                return (true, None);
            }
            (false, None)
        });
        if redraw {
            let _ = flow.update(cx, |_, cx| {
                if let Some(edit) = edit {
                    cx.emit(edit);
                }
                cx.notify();
            });
        }
    }
}

impl FlowGraph {
    fn hovered_wire_position<'a>(&self, state: &'a FlowState) -> Option<(&'a FlowEdge, f32, f32)> {
        let hover = self.hovered_wire.as_ref()?;
        if hover.viewport != state.viewport
            || state.connecting.is_some()
            || state.drag_state.is_some()
            || state.pan_drag.is_some()
            || state.selection_box.is_some()
        {
            return None;
        }
        let edge = state
            .edges
            .iter()
            .find(|edge| edge.deletable && hover.matches(edge))?;
        let (x, y) = edges::compute_edge_label_position(state, edge)?;
        let bounds = state.canvas_bounds()?;
        let half = px(WIRE_ACTION_HALF);
        if px(x) - half < bounds.left()
            || px(x) + half > bounds.right()
            || px(y) - half < bounds.top()
            || px(y) + half > bounds.bottom()
        {
            return None;
        }
        Some((edge, x, y))
    }

    fn hover_wire(&mut self, mx: f32, my: f32, cx: &mut Context<Self>) {
        let state = self.state.read(cx);
        // Keep the affordance reachable across the entire button, not only
        // where the underlying wire intersects the icon.
        if self.hovered_wire_position(state).is_some_and(|(_, x, y)| {
            (mx - x).abs() <= WIRE_ACTION_HALF && (my - y).abs() <= WIRE_ACTION_HALF
        }) {
            return;
        }
        let hit = edges::hit_test_edge(state, mx, my, 5.0, |edge| edge.deletable);
        let changed = match (&self.hovered_wire, hit) {
            (Some(current), Some(edge)) => {
                current.viewport != state.viewport || !current.matches(edge)
            }
            (None, None) => false,
            _ => true,
        };
        if changed {
            self.hovered_wire = hit.map(|edge| HoveredWire {
                edge: edge.clone(),
                viewport: state.viewport,
            });
            cx.notify();
        }
    }

    fn render_wire_action(&self, cx: &mut App) -> Option<AnyElement> {
        let renderer = self.wire_action_renderer.as_ref()?;
        let state = self.state.read(cx);
        let (edge, x, y) = self.hovered_wire_position(state)?;
        let origin = state.canvas_origin;
        let edge = edge.clone();
        Some(
            div()
                .absolute()
                .left(px(x - origin.x - WIRE_ACTION_HALF))
                .top(px(y - origin.y - WIRE_ACTION_HALF))
                .size(px(2.0 * WIRE_ACTION_HALF))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(renderer(&edge, cx))
                .into_any_element(),
        )
    }
}

impl Render for FlowGraph {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity_id = cx.entity_id();
        let flow = cx.entity().downgrade();
        let external_edits = self.external_edits;

        // Read state, extract what we need, then release the borrow
        let (
            viewport,
            is_panning,
            is_connecting,
            connecting_draft,
            selection_box,
            visible_nodes,
            edge_label_elements,
        ) = {
            let state = self.state.read(cx);
            let viewport = state.viewport;
            let is_panning = state.pan_drag.is_some();
            let is_connecting = state.connecting.is_some();
            let connecting_draft = state.connecting.clone();
            let selection_box = state.selection_box;

            let canvas_size = state.canvas_bounds().map(|bounds| bounds.size);
            let mut visible_nodes: Vec<_> = state
                .nodes
                .iter()
                .filter(|node| {
                    !node.hidden
                        && canvas_size.is_none_or(|size| Self::node_is_visible(node, viewport, size))
                })
                .cloned()
                .collect();
            visible_nodes.sort_by_key(|node| node.z_index);

            // Edge labels
            let bg = self.bg_color;
            let mut edge_label_elements: Vec<AnyElement> = Vec::new();
            for edge in &state.edges {
                if let Some(ref label) = edge.label {
                    if let Some((lx, ly)) = edges::compute_edge_label_position(state, edge) {
                        if let Some(bounds) = state.canvas_bounds()
                            && (lx < bounds.left().as_f32()
                                || lx > bounds.right().as_f32()
                                || ly < bounds.top().as_f32()
                                || ly > bounds.bottom().as_f32())
                        {
                            continue;
                        }
                        let label_color = edge.color.unwrap_or(0xb1b1b7);
                        edge_label_elements.push(
                            div()
                                .absolute()
                                .left(px(lx - state.canvas_origin.x))
                                .top(px(ly - state.canvas_origin.y))
                                .px_2()
                                .py_0p5()
                                .bg(gpui::rgb(bg))
                                .rounded_sm()
                                .text_xs()
                                .text_color(gpui::rgb(label_color))
                                .child(label.to_string())
                                .into_any_element(),
                        );
                    }
                }
            }

            (
                viewport,
                is_panning,
                is_connecting,
                connecting_draft,
                selection_box,
                visible_nodes,
                edge_label_elements,
            )
        }; // state borrow ends here

        // Render only visible nodes
        let mut node_elements: Vec<AnyElement> = Vec::with_capacity(visible_nodes.len());
        for node in &visible_nodes {
            node_elements.push(self.render_node(
                node,
                &viewport,
                connecting_draft
                    .as_ref()
                    .and_then(|draft| draft.snap_target.as_ref()),
                entity_id,
                window,
                cx,
            ));
        }

        let wire_action = self.render_wire_action(cx);
        let hover_enabled = self.wire_action_renderer.is_some();
        let hover_flow = flow.clone();
        let leave_flow = flow.clone();
        let state_for_canvas = self.state.clone();
        let viewport_for_canvas = viewport;
        let bg_color = self.bg_color;
        let grid_color = self.grid_color;
        let marquee_color = self.marquee_color;
        let edge_color = self.edge_color;
        let edge_selected_color = self.edge_selected_color;
        let bg_pattern = self.bg_pattern;
        let grid_gap = self.grid_gap;
        let state_for_scroll = self.state.clone();
        let state_for_mouse_down = self.state.clone();
        let state_for_mouse_move = self.state.clone();
        let state_for_mouse_up = self.state.clone();
        let state_for_key = self.state.clone();
        let state_for_pinch = self.state.clone();

        div()
            .id("flow-graph")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_hidden()
            .relative()
            .bg(gpui::rgb(bg_color))
            .cursor(if is_panning {
                CursorStyle::ClosedHand
            } else if is_connecting {
                CursorStyle::Crosshair
            } else {
                CursorStyle::Arrow
            })
            // Background grid + edge painting layer
            .child(
                canvas(
                    {
                        let state = self.state.clone();
                        move |bounds, _, cx| {
                            if state.update(cx, |state, _| state.measure_canvas(bounds)) {
                                cx.notify(entity_id);
                            }
                        }
                    },
                    move |bounds, _: (), window, cx| {
                        Self::paint_grid(
                            &bounds,
                            &viewport_for_canvas,
                            grid_color,
                            grid_gap,
                            bg_pattern,
                            window,
                        );
                        let state = state_for_canvas.read(cx);
                        edges::paint_edges(state, edge_color, edge_selected_color, window);

                        // Paint draft connection line
                        if let Some(ref draft) = connecting_draft {
                            Self::paint_connection_draft(draft, window);
                        }

                        // Paint selection box
                        if let Some(ref sel) = selection_box {
                            Self::paint_selection_box(sel, marquee_color, window);
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            // Node layer
            .children(node_elements)
            // Edge labels
            .children(edge_label_elements)
            .children(wire_action)
            .when(hover_enabled, |canvas| {
                canvas.on_hover(move |inside, _, cx| {
                    if !inside {
                        let _ = leave_flow.update(cx, |this, cx| {
                            if this.hovered_wire.take().is_some() {
                                cx.notify();
                            }
                        });
                    }
                })
            })
            // Mouse down on empty space → start panning, deselect, or edge selection
            .on_mouse_down(MouseButton::Left, {
                let entity_id = entity_id;
                let focus = self.focus_handle.clone();
                move |event, window, cx| {
                    window.focus(&focus, cx);
                    let mx = event.position.x.as_f32();
                    let my = event.position.y.as_f32();
                    state_for_mouse_down.update(cx, |state, _| {
                        if state.drag_state.is_some() || state.connecting.is_some() {
                            return;
                        }
                        let additive = event.modifiers.platform || event.modifiers.control;
                        if let Some(edge_id) = edges::hit_test_edges(state, mx, my, 5.0) {
                            state.select_edge(&edge_id, additive || event.modifiers.shift);
                        } else if event.modifiers.shift {
                            state.start_marquee((mx, my), additive);
                        } else {
                            if !additive {
                                state.clear_selection();
                            }
                            state.pan_drag = Some(PanDragState {
                                start_mouse: (mx, my),
                                start_viewport: (state.viewport.x, state.viewport.y),
                            });
                        }
                    });
                    cx.notify(entity_id);
                }
            })
            // Global mouse move → handle dragging, panning, or connecting
            .on_mouse_move({
                let entity_id = entity_id;
                move |event, _window, cx| {
                    let mouse_pos = event.position;
                    let mx = mouse_pos.x.as_f32();
                    let my = mouse_pos.y.as_f32();

                    let changed = state_for_mouse_move.update(cx, |state, _| {
                        if state.selection_box.is_some() {
                            state.update_marquee((mx, my));
                            true
                        } else if let Some(mut draft) = state.connecting.take() {
                            let snap = state.find_snap_target(&draft, mx, my);
                            draft.to_point = snap.as_ref().map_or((mx, my), |target| target.point);
                            draft.snap_target = snap;
                            state.connecting = Some(draft);
                            true
                        } else if state.drag_state.is_some() {
                            state.update_node_drag((mx, my))
                        } else if let Some(pan) = state.pan_drag {
                            state.viewport.x = pan.start_viewport.0 + (mx - pan.start_mouse.0);
                            state.viewport.y = pan.start_viewport.1 + (my - pan.start_mouse.1);
                            true
                        } else {
                            false
                        }
                    });

                    if changed {
                        cx.notify(entity_id);
                    } else if hover_enabled && event.pressed_button.is_none() {
                        let _ = hover_flow.update(cx, |this, cx| this.hover_wire(mx, my, cx));
                    }
                }
            })
            // Global mouse up → end dragging, panning, or cancel connection
            .on_mouse_up(MouseButton::Left, {
                let state = state_for_mouse_up.clone();
                let flow = flow.clone();
                move |event, _, cx| {
                    Self::release_pointer(&state, &flow, event, true, external_edits, cx)
                }
            })
            .on_mouse_up_out(MouseButton::Left, move |event, _, cx| {
                Self::release_pointer(&state_for_mouse_up, &flow, event, false, external_edits, cx)
            })
            // Keyboard shortcuts (delete, undo/redo)
            .on_key_down({
                let entity_id = entity_id;
                let focus = self.focus_handle.clone();
                move |event: &KeyDownEvent, window, cx| {
                    let key: &str = event.keystroke.key.as_ref();

                    // Only handle destructive keys (delete/backspace) when the
                    // flow graph itself is focused — not when a child element
                    // (like an Input inside a node) has focus.
                    let graph_focused = focus.is_focused(window);

                    // RawWeave owns graph/parameter history; canvas-only undo
                    // would restore nodes without their persisted parameters.
                    // Select all: Cmd+A
                    if key == "a" && event.keystroke.modifiers.platform && graph_focused {
                        state_for_key.update(cx, |state, _| {
                            state.select_all();
                        });
                        cx.notify(entity_id);
                        return;
                    }

                    if (key == "backspace" || key == "delete") && graph_focused && !external_edits {
                        state_for_key.update(cx, |state, _| {
                            state.push_undo();
                            // Collect IDs of selected deletable nodes
                            let node_ids_to_remove: HashSet<NodeId> = state
                                .nodes
                                .iter()
                                .filter(|n| n.selected && n.deletable)
                                .map(|n| n.id.clone())
                                .collect();

                            // Remove edges connected to deleted nodes + selected edges
                            state.edges.retain(|e| {
                                let connected_to_removed = node_ids_to_remove.contains(&e.source)
                                    || node_ids_to_remove.contains(&e.target);
                                let selected_and_deletable = e.selected && e.deletable;
                                !connected_to_removed && !selected_and_deletable
                            });

                            // Remove selected nodes
                            state.nodes.retain(|n| !node_ids_to_remove.contains(&n.id));
                            if !node_ids_to_remove.is_empty() {
                                state.rebuild_lookup();
                            }
                        });
                        cx.notify(entity_id);
                    }
                }
            })
            // Wheel zooms at the cursor; Shift+wheel retains trackpad/sideways pan.
            .on_scroll({
                move |event, _window, cx| {
                    let delta = event.delta.pixel_delta(px(20.0));
                    let mouse_pos = event.position;

                    if !event.modifiers.shift || event.modifiers.platform || event.modifiers.control
                    {
                        // Positive GPUI wheel delta is wheel-up. Multiplicative steps
                        // keep wheel-down reciprocal and useful at every zoom level.
                        let factor = (delta.y.as_f32() * 0.002).exp();
                        state_for_scroll.update(cx, |state, _| {
                            let mx = mouse_pos.x.as_f32() - state.canvas_origin.x;
                            let my = mouse_pos.y.as_f32() - state.canvas_origin.y;
                            state.zoom_at(factor, mx, my);
                        });
                    } else {
                        // Pan
                        state_for_scroll.update(cx, |state, _| {
                            state.viewport.x += delta.x.as_f32();
                            state.viewport.y += delta.y.as_f32();
                        });
                    }

                    cx.notify(entity_id);
                }
            })
            // Pinch to zoom (macOS trackpad / Linux Wayland)
            .on_pinch({
                move |event, _window, cx| {
                    let mouse_pos = event.position;
                    let zoom_delta = event.delta;
                    state_for_pinch.update(cx, |state, _| {
                        let mx = mouse_pos.x.as_f32() - state.canvas_origin.x;
                        let my = mouse_pos.y.as_f32() - state.canvas_origin.y;
                        state.zoom_at(1.0 + zoom_delta, mx, my);
                    });
                    cx.notify(entity_id);
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{FlowGraph, FlowNode, Viewport, px, size};

    #[test]
    fn culling_uses_zoomed_node_size_and_embedded_canvas_dimensions() {
        let canvas = size(px(200.0), px(140.0));
        let node = FlowNode::new("partly-visible", -270.0, 0.0).size(300.0, 80.0);
        let viewport = Viewport { x: 0.0, y: 0.0, zoom: 2.0 };
        assert!(FlowGraph::node_is_visible(&node, viewport, canvas));
        let node = FlowNode::new("left-of-canvas", -480.0, 0.0).size(300.0, 80.0);
        let viewport = Viewport { x: 0.0, y: 0.0, zoom: 0.25 };
        assert!(!FlowGraph::node_is_visible(&node, viewport, canvas));
        let node = FlowNode::new("beyond-embedded-canvas", 240.0, 20.0).size(20.0, 80.0);
        assert!(!FlowGraph::node_is_visible(&node, Viewport::default(), canvas));
    }
}
