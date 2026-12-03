use std::collections::{HashMap, HashSet};

use gpui::{Bounds, Pixels, SharedString};

use crate::types::*;

/// Resolved handle position in screen coordinates, stored after layout.
#[derive(Debug, Clone)]
pub struct ResolvedHandle {
    pub node_id: NodeId,
    pub handle_id: Option<SharedString>,
    pub handle_type: HandleType,
    pub position: HandlePosition,
    pub bounds: Bounds<Pixels>,
}

/// Key for looking up a handle: (node_id, handle_id).
pub type HandleKey = (NodeId, Option<SharedString>);

/// A snapshot of the graph state for undo/redo.
#[derive(Clone)]
struct HistoryEntry {
    nodes: Vec<FlowNode>,
    edges: Vec<FlowEdge>,
}

/// The central state store for a flow graph. Wrapped in `Entity<FlowState>`.
pub struct FlowState {
    pub nodes: Vec<FlowNode>,
    pub edges: Vec<FlowEdge>,
    node_lookup: HashMap<NodeId, usize>,
    pub viewport: Viewport,
    /// Global origin of the embedded canvas; node positions remain local.
    pub canvas_origin: FlowPoint,
    canvas_bounds: Option<Bounds<Pixels>>,
    pub handle_bounds: HashMap<HandleKey, ResolvedHandle>,
    // Interaction state
    pub drag_state: Option<DragState>,
    pub pan_drag: Option<PanDragState>,
    pub connecting: Option<ConnectionDraft>,
    pub selection_box: Option<SelectionBox>,
    marquee_selection: HashSet<NodeId>,
    drag_started: bool,
    drag_click_selection: Option<NodeId>,
    selection_revision: u64,
    position_revision: u64,
    // Undo/redo
    undo_stack: Vec<HistoryEntry>,
    redo_stack: Vec<HistoryEntry>,
    // Config
    pub min_zoom: f32,
    pub max_zoom: f32,
    fitted_min_zoom: Option<f32>,
    pub snap_to_grid: bool,
    pub snap_grid: (f32, f32),
    pub connection_radius: f32,
    pub connection_validator: Option<std::rc::Rc<dyn Fn(&Connection) -> bool>>,
}

impl FlowState {
    pub fn new(nodes: Vec<FlowNode>, edges: Vec<FlowEdge>) -> Self {
        let mut node_lookup = HashMap::new();
        for (i, node) in nodes.iter().enumerate() {
            node_lookup.insert(node.id.clone(), i);
        }

        Self {
            nodes,
            edges,
            node_lookup,
            viewport: Viewport::default(),
            canvas_origin: FlowPoint::new(0.0, 0.0),
            canvas_bounds: None,
            handle_bounds: HashMap::new(),
            drag_state: None,
            pan_drag: None,
            connecting: None,
            selection_box: None,
            marquee_selection: HashSet::new(),
            drag_started: false,
            drag_click_selection: None,
            selection_revision: 0,
            position_revision: 0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            min_zoom: 0.25,
            max_zoom: 2.5,
            fitted_min_zoom: None,
            snap_to_grid: false,
            snap_grid: (20.0, 20.0),
            connection_radius: 24.0,
            connection_validator: None,
        }
    }

    /// Rebuild the node lookup index.
    pub fn rebuild_lookup(&mut self) {
        self.node_lookup.clear();
        for (i, node) in self.nodes.iter().enumerate() {
            self.node_lookup.insert(node.id.clone(), i);
        }
    }

    /// Push the current state onto the undo stack. Call before destructive operations.
    pub fn push_undo(&mut self) {
        self.undo_stack.push(HistoryEntry {
            nodes: self.nodes.clone(),
            edges: self.edges.clone(),
        });
        // Clear redo stack on new action
        self.redo_stack.clear();
        // Limit history size
        if self.undo_stack.len() > 100 {
            self.undo_stack.remove(0);
        }
    }

    /// Undo the last operation. Returns true if undo was performed.
    pub fn undo(&mut self) -> bool {
        if let Some(entry) = self.undo_stack.pop() {
            self.redo_stack.push(HistoryEntry {
                nodes: self.nodes.clone(),
                edges: self.edges.clone(),
            });
            self.nodes = entry.nodes;
            self.edges = entry.edges;
            self.rebuild_lookup();
            true
        } else {
            false
        }
    }

    /// Redo the last undone operation. Returns true if redo was performed.
    pub fn redo(&mut self) -> bool {
        if let Some(entry) = self.redo_stack.pop() {
            self.undo_stack.push(HistoryEntry {
                nodes: self.nodes.clone(),
                edges: self.edges.clone(),
            });
            self.nodes = entry.nodes;
            self.edges = entry.edges;
            self.rebuild_lookup();
            true
        } else {
            false
        }
    }

    /// Get a node by ID.
    pub fn get_node(&self, id: &NodeId) -> Option<&FlowNode> {
        self.get_node_by_id(id.as_ref())
    }

    /// Lookup a node by its string ID without constructing a `SharedString`.
    pub fn get_node_by_id(&self, id: &str) -> Option<&FlowNode> {
        self.node_lookup.get(id).map(|&i| &self.nodes[i])
    }

    /// Get a mutable node by ID.
    pub fn get_node_mut(&mut self, id: &NodeId) -> Option<&mut FlowNode> {
        self.node_lookup.get(id).map(|&i| &mut self.nodes[i])
    }

    /// Set all nodes, rebuilding the index.
    pub fn set_nodes(&mut self, nodes: Vec<FlowNode>) {
        self.nodes = nodes;
        self.rebuild_lookup();
        self.bump_selection();
    }

    /// Set all edges.
    pub fn set_edges(&mut self, edges: Vec<FlowEdge>) {
        self.edges = edges;
        self.bump_selection();
    }

    /// Measured window-space bounds of the graph element, not of its host window.
    pub fn canvas_bounds(&self) -> Option<Bounds<Pixels>> {
        self.canvas_bounds
    }

    pub(crate) fn measure_canvas(&mut self, bounds: Bounds<Pixels>) -> bool {
        self.canvas_origin =
            FlowPoint::new(bounds.origin.x.as_f32(), bounds.origin.y.as_f32());
        if self.canvas_bounds == Some(bounds) {
            return false;
        }
        self.canvas_bounds = Some(bounds);
        true
    }

    pub fn selection_revision(&self) -> u64 {
        self.selection_revision
    }

    pub fn position_revision(&self) -> u64 {
        self.position_revision
    }

    fn bump_selection(&mut self) {
        self.selection_revision = self.selection_revision.wrapping_add(1);
    }

    fn replace_selection(&mut self, node: Option<usize>, edge: Option<&EdgeId>) {
        let mut changed = false;
        for (i, n) in self.nodes.iter_mut().enumerate() {
            let selected = node == Some(i);
            changed |= n.selected != selected;
            n.selected = selected;
        }
        for e in &mut self.edges {
            let selected = edge == Some(&e.id);
            changed |= e.selected != selected;
            e.selected = selected;
        }
        if changed {
            self.bump_selection();
        }
    }

    pub fn clear_selection(&mut self) {
        self.replace_selection(None, None);
    }

    /// Select a node without starting a drag. Additive selection toggles its membership.
    pub fn select_node(&mut self, id: &str, additive: bool) -> bool {
        let Some(&i) = self
            .node_lookup
            .get(id)
            .filter(|&&i| self.nodes[i].selectable && !self.nodes[i].hidden)
        else {
            return false;
        };
        if additive {
            self.nodes[i].selected = !self.nodes[i].selected;
            self.bump_selection();
        } else {
            self.replace_selection(Some(i), None);
        }
        true
    }

    pub(crate) fn select_edge(&mut self, id: &EdgeId, additive: bool) {
        if additive {
            if let Some(edge) = self.edges.iter_mut().find(|edge| edge.id == *id) {
                edge.selected = !edge.selected;
                self.bump_selection();
            }
        } else {
            self.replace_selection(None, Some(id));
        }
    }

    pub(crate) fn start_marquee(&mut self, start: (f32, f32), additive: bool) {
        self.marquee_selection.clear();
        if additive {
            self.marquee_selection.extend(
                self.nodes
                    .iter()
                    .filter(|node| node.selected)
                    .map(|node| node.id.clone()),
            );
        } else {
            self.clear_selection();
        }
        self.selection_box = Some(SelectionBox { start, current: start });
    }

    pub(crate) fn update_marquee(&mut self, current: (f32, f32)) {
        let Some(sel) = self.selection_box.as_mut() else {
            return;
        };
        sel.current = current;
        let (sx, sy) = (sel.start.0.min(current.0), sel.start.1.min(current.1));
        let (ex, ey) = (sel.start.0.max(current.0), sel.start.1.max(current.1));
        let mut changed = false;
        for node in &mut self.nodes {
            let (nx, ny) = self.viewport.flow_to_screen(node.position);
            let (nx, ny) = (nx + self.canvas_origin.x, ny + self.canvas_origin.y);
            let nw = node.measured_width.map_or(150.0, |p| p.as_f32()) * self.viewport.zoom;
            let nh = node.measured_height.map_or(40.0, |p| p.as_f32()) * self.viewport.zoom;
            let selected = self.marquee_selection.contains(&node.id)
                || (!node.hidden
                    && node.selectable
                    && ex - sx >= 1.0
                    && ey - sy >= 1.0
                    && nx < ex
                    && nx + nw > sx
                    && ny < ey
                    && ny + nh > sy);
            changed |= node.selected != selected;
            node.selected = selected;
        }
        if changed {
            self.bump_selection();
        }
    }

    pub(crate) fn finish_marquee(&mut self) {
        self.selection_box = None;
        self.marquee_selection.clear();
    }

    pub(crate) fn start_node_drag(
        &mut self,
        id: &NodeId,
        origin_mouse: (f32, f32),
        select_on_click: bool,
    ) {
        if !self.get_node(id).is_some_and(|n| n.selected && n.draggable) {
            return;
        }
        self.drag_started = false;
        self.drag_click_selection = select_on_click.then(|| id.clone());
        let node_origins = self
            .nodes
            .iter_mut()
            .filter(|node| node.selected && node.draggable && !node.hidden)
            .map(|node| {
                node.dragging = true;
                (node.id.clone(), node.position)
            })
            .collect();
        self.drag_state = Some(DragState { origin_mouse, node_origins });
    }

    pub(crate) fn update_node_drag(&mut self, (mx, my): (f32, f32)) -> bool {
        let Some(drag) = &self.drag_state else {
            return false;
        };
        let dx = mx - drag.origin_mouse.0;
        let dy = my - drag.origin_mouse.1;
        if !self.drag_started && dx * dx + dy * dy < 4.0 {
            return false;
        }
        self.drag_started = true;
        let (dx, dy) = (dx / self.viewport.zoom, dy / self.viewport.zoom);
        let (gx, gy) = self.snap_grid;
        let mut changed = false;
        for (id, origin) in &drag.node_origins {
            let Some(&i) = self.node_lookup.get(id) else {
                continue;
            };
            let node = &mut self.nodes[i];
            let mut position = FlowPoint::new(origin.x + dx, origin.y + dy);
            if self.snap_to_grid {
                position.x = (position.x / gx).round() * gx;
                position.y = (position.y / gy).round() * gy;
            }
            changed |= node.position != position;
            node.position = position;
        }
        if changed {
            self.position_revision = self.position_revision.wrapping_add(1);
        }
        changed
    }

    /// Finish a move and return only nodes whose final positions differ from their origins.
    pub fn finish_node_drag(&mut self) -> Vec<(NodeId, FlowPoint)> {
        let Some(mut drag) = self.drag_state.take() else {
            return Vec::new();
        };
        if let Some(id) = self.drag_click_selection.take()
            && !self.drag_started
        {
            self.select_node(id.as_ref(), false);
        }
        self.drag_started = false;
        drag.node_origins.retain_mut(|(id, origin)| {
            let Some(node) = self.get_node_mut(id) else {
                return false;
            };
            node.dragging = false;
            if node.position == *origin {
                return false;
            }
            *origin = node.position;
            true
        });
        drag.node_origins
    }

    /// Forget interactions tied to the old canvas contents before a topology rebuild.
    pub fn reset_gestures(&mut self) {
        self.drag_state = None;
        self.drag_started = false;
        self.drag_click_selection = None;
        self.connecting = None;
        self.pan_drag = None;
        self.finish_marquee();
    }

    /// Apply a batch of node changes.
    pub fn apply_node_changes(&mut self, changes: &[NodeChange]) {
        let mut needs_rebuild = false;

        for change in changes {
            match change {
                NodeChange::Position {
                    id,
                    position,
                    dragging,
                } => {
                    if let Some(node) = self.get_node_mut(id) {
                        node.position = *position;
                        node.dragging = *dragging;
                    }
                }
                NodeChange::Dimensions { id, width, height } => {
                    if let Some(node) = self.get_node_mut(id) {
                        node.measured_width = Some(*width);
                        node.measured_height = Some(*height);
                    }
                }
                NodeChange::Select { id, selected } => {
                    if let Some(node) = self.get_node_mut(id) {
                        node.selected = *selected;
                    }
                }
                NodeChange::Remove { id } => {
                    if let Some(&idx) = self.node_lookup.get(id) {
                        self.nodes.remove(idx);
                        needs_rebuild = true;
                    }
                }
            }
        }

        if needs_rebuild {
            self.rebuild_lookup();
        }
    }

    /// Apply a batch of edge changes.
    pub fn apply_edge_changes(&mut self, changes: &[EdgeChange]) {
        for change in changes {
            match change {
                EdgeChange::Select { id, selected } => {
                    if let Some(edge) = self.edges.iter_mut().find(|e| e.id == *id) {
                        edge.selected = *selected;
                    }
                }
                EdgeChange::Remove { id } => {
                    self.edges.retain(|e| e.id != *id);
                }
            }
        }
    }

    /// Set the viewport, clamping zoom to min/max.
    pub fn set_viewport(&mut self, viewport: Viewport) {
        self.viewport = Viewport {
            x: viewport.x,
            y: viewport.y,
            zoom: viewport.zoom.clamp(self.min_zoom, self.max_zoom),
        };
    }

    /// Register a resolved handle position (called during layout).
    pub fn set_handle_bounds(&mut self, key: HandleKey, resolved: ResolvedHandle) {
        self.handle_bounds.insert(key, resolved);
    }

    /// Where a handle sits on its node, resolved by id **and** direction.
    ///
    /// Inputs and outputs frequently share a port id (Exposure, Output, Crop all
    /// name theirs `image`), so matching on the id alone would anchor an outgoing
    /// edge to the node's own input.
    pub fn handle_position(
        &self,
        node_id: &NodeId,
        handle_id: &Option<SharedString>,
        handle_type: HandleType,
    ) -> Option<HandlePosition> {
        let node = self.get_node(node_id)?;
        handle_id
            .as_ref()
            .and_then(|id| {
                node.handles.iter().find(|handle| {
                    handle.handle_type == handle_type && handle.id.as_ref() == Some(id)
                })
            })
            .or_else(|| {
                node.handles
                    .iter()
                    .find(|handle| handle.handle_type == handle_type)
            })
            .map(|handle| handle.position)
            .or(Some(match handle_type {
                HandleType::Source => HandlePosition::Right,
                HandleType::Target => HandlePosition::Left,
            }))
    }

    /// Find the screen-space center of a handle.
    ///
    /// Computes the position directly from the node's flow coordinates + viewport,
    /// using measured wrapper dimensions when available.
    pub fn find_handle_center(
        &self,
        node_id: &NodeId,
        handle_id: &Option<SharedString>,
        handle_position: HandlePosition,
    ) -> Option<(f32, f32)> {
        let node = self.get_node(node_id)?;
        let (sx, sy) = self.viewport.flow_to_screen(node.position);
        let (sx, sy) = (sx + self.canvas_origin.x, sy + self.canvas_origin.y);
        let mut side_count = 0;
        let mut index = None;
        let mut offset = None;
        for handle in node.handles.iter().filter(|h| h.position == handle_position) {
            if side_count == 0 {
                offset = handle.offset;
            }
            if index.is_none() && handle.id == *handle_id {
                index = Some(side_count);
                offset = handle.offset;
                if offset.is_some() {
                    break; // Fixed offsets do not depend on spacing among siblings.
                }
            }
            side_count += 1;
        }
        let fraction = (index.unwrap_or(0) + 1) as f32 / (side_count + 1).max(2) as f32;

        // Use measured wrapper dimensions if available, otherwise estimate.
        // measured_width/height store the full wrapper size (set by the measurement canvas).
        let w = node.measured_width.map(|p| p.as_f32()).unwrap_or(114.0) * self.viewport.zoom;
        let h = node.measured_height.map(|p| p.as_f32()).unwrap_or(54.0) * self.viewport.zoom;

        let offset = offset.map(|value| value * self.viewport.zoom);
        let (cx, cy) = match handle_position {
            HandlePosition::Top => (sx + offset.unwrap_or(w * fraction), sy),
            HandlePosition::Bottom => (sx + offset.unwrap_or(w * fraction), sy + h),
            HandlePosition::Left => (sx, sy + offset.unwrap_or(h * fraction)),
            HandlePosition::Right => (sx + w, sy + offset.unwrap_or(h * fraction)),
        };
        Some((cx, cy))
    }

    /// Fit the viewport to show all nodes with padding.
    pub fn fit_view(&mut self, padding: f32, container_width: f32, container_height: f32) {
        if container_width <= 0.0 || container_height <= 0.0 {
            return;
        }

        let mut min_x = f32::MAX;
        let mut min_y = f32::MAX;
        let mut max_x = f32::MIN;
        let mut max_y = f32::MIN;

        for node in &self.nodes {
            if node.hidden {
                continue;
            }
            let w = node.measured_width.map(|p| p.as_f32()).unwrap_or(150.0);
            let h = node.measured_height.map(|p| p.as_f32()).unwrap_or(40.0);
            min_x = min_x.min(node.position.x);
            min_y = min_y.min(node.position.y);
            max_x = max_x.max(node.position.x + w);
            max_y = max_y.max(node.position.y + h);
        }

        let content_width = max_x - min_x;
        let content_height = max_y - min_y;

        if content_width <= 0.0 || content_height <= 0.0 {
            return;
        }

        let padding_x = padding.clamp(0.0, container_width / 4.0);
        let padding_y = padding.clamp(0.0, container_height / 4.0);
        let zoom_x = (container_width - padding_x * 2.0) / content_width;
        let zoom_y = (container_height - padding_y * 2.0) / content_height;
        // Fitting is an overview action, not a manual zoom step. Large graphs
        // must fit even when the required zoom is below the working range.
        let zoom = zoom_x.min(zoom_y).min(self.max_zoom);
        if !zoom.is_finite() || zoom <= 0.0 {
            return;
        }

        self.fitted_min_zoom = (zoom < self.min_zoom).then_some(zoom);
        self.viewport.zoom = zoom;
        self.set_center(
            min_x + content_width / 2.0,
            min_y + content_height / 2.0,
            container_width,
            container_height,
        );
    }

    /// Zoom in by a step, centered on the container center.
    pub fn zoom_in(&mut self, container_width: f32, container_height: f32) {
        self.zoom_at(1.2, container_width / 2.0, container_height / 2.0);
    }

    /// Zoom out by a step, centered on the container center.
    pub fn zoom_out(&mut self, container_width: f32, container_height: f32) {
        self.zoom_at(1.0 / 1.2, container_width / 2.0, container_height / 2.0);
    }

    pub(crate) fn zoom_at(&mut self, factor: f32, x: f32, y: f32) {
        let old_zoom = self.viewport.zoom;
        // A huge graph lowers the manual range only as far as its last Fit.
        let min_zoom = self.min_zoom.min(self.fitted_min_zoom.unwrap_or(old_zoom));
        let new_zoom = (old_zoom * factor).clamp(min_zoom, self.max_zoom);
        if old_zoom != new_zoom {
            self.viewport.x = x - (x - self.viewport.x) * (new_zoom / old_zoom);
            self.viewport.y = y - (y - self.viewport.y) * (new_zoom / old_zoom);
            self.viewport.zoom = new_zoom;
        }
    }

    /// Center the viewport on a specific flow coordinate.
    pub fn set_center(
        &mut self,
        flow_x: f32,
        flow_y: f32,
        container_width: f32,
        container_height: f32,
    ) {
        self.viewport.x = container_width / 2.0 - flow_x * self.viewport.zoom;
        self.viewport.y = container_height / 2.0 - flow_y * self.viewport.zoom;
    }

    /// Select all nodes and edges.
    pub fn select_all(&mut self) {
        let mut changed = false;
        for node in &mut self.nodes {
            if node.selectable && !node.hidden && !node.selected {
                node.selected = true;
                changed = true;
            }
        }
        for edge in &mut self.edges {
            if edge.selectable && !edge.hidden && !edge.selected {
                edge.selected = true;
                changed = true;
            }
        }
        if changed {
            self.bump_selection();
        }
    }

    /// Get nodes that have edges pointing TO the given node.
    pub fn get_incomers(&self, node_id: &NodeId) -> Vec<&FlowNode> {
        self.edges
            .iter()
            .filter(|e| e.target == *node_id)
            .filter_map(|e| self.get_node(&e.source))
            .collect()
    }

    /// Get nodes that the given node has edges pointing TO.
    pub fn get_outgoers(&self, node_id: &NodeId) -> Vec<&FlowNode> {
        self.edges
            .iter()
            .filter(|e| e.source == *node_id)
            .filter_map(|e| self.get_node(&e.target))
            .collect()
    }

    /// Get all edges connected to a node (as source or target).
    pub fn get_connected_edges(&self, node_id: &NodeId) -> Vec<&FlowEdge> {
        self.edges
            .iter()
            .filter(|e| e.source == *node_id || e.target == *node_id)
            .collect()
    }

    /// Find the nearest valid handle to snap to during connection dragging.
    pub fn find_snap_target(
        &self,
        draft: &ConnectionDraft,
        mouse_x: f32,
        mouse_y: f32,
    ) -> Option<SnapTarget> {
        let radius_squared = self.connection_radius * self.connection_radius;
        let mut best: Option<(f32, SnapTarget)> = None;

        for node in &self.nodes {
            if node.hidden || !node.connectable {
                continue;
            }
            // Can't connect to the same node
            if node.id == draft.from_node {
                continue;
            }

            for handle in &node.handles {
                // Source→Target or Target→Source only
                if handle.handle_type == draft.from_type {
                    continue;
                }
                // Check per-handle connectable flag
                if !handle.is_connectable {
                    continue;
                }

                let Some((hx, hy)) =
                    self.find_handle_center(&node.id, &handle.id, handle.position)
                else {
                    continue;
                };
                let dx = mouse_x - hx;
                let dy = mouse_y - hy;
                let distance_squared = dx * dx + dy * dy;
                if distance_squared > radius_squared
                    || best.as_ref().is_some_and(|(best, _)| distance_squared >= *best)
                {
                    continue;
                }

                let connection = if draft.from_type == HandleType::Source {
                    Connection {
                        source: draft.from_node.clone(),
                        source_handle: draft.from_handle.clone(),
                        target: node.id.clone(),
                        target_handle: handle.id.clone(),
                    }
                } else {
                    Connection {
                        source: node.id.clone(),
                        source_handle: handle.id.clone(),
                        target: draft.from_node.clone(),
                        target_handle: draft.from_handle.clone(),
                    }
                };
                if self.is_valid_connection(&connection) {
                    best = Some((
                        distance_squared,
                        SnapTarget {
                            node_id: node.id.clone(),
                            handle_id: handle.id.clone(),
                            handle_type: handle.handle_type,
                            position: handle.position,
                            point: (hx, hy),
                        },
                    ));
                }
            }
        }

        best.map(|(_, target)| target)
    }

    /// Check if a connection is valid (default rules).
    pub fn is_valid_connection(&self, connection: &Connection) -> bool {
        if self
            .connection_validator
            .as_ref()
            .is_some_and(|validator| !validator(connection))
        {
            return false;
        }
        let valid_handle = |node_id: &NodeId, id: &Option<SharedString>, kind| {
            self.get_node(node_id).is_some_and(|node| {
                node.connectable
                    && !node.hidden
                    && node.handles.iter().any(|handle| {
                        handle.id == *id && handle.handle_type == kind && handle.is_connectable
                    })
            })
        };
        if !valid_handle(
            &connection.source,
            &connection.source_handle,
            HandleType::Source,
        ) || !valid_handle(
            &connection.target,
            &connection.target_handle,
            HandleType::Target,
        ) {
            return false;
        }
        // No self-connections
        if connection.source == connection.target {
            return false;
        }

        // No duplicate edges
        let duplicate = self.edges.iter().any(|e| {
            e.source == connection.source
                && e.target == connection.target
                && e.source_handle == connection.source_handle
                && e.target_handle == connection.target_handle
        });
        if duplicate {
            return false;
        }

        true
    }

    /// Add an edge from a completed connection.
    pub fn add_edge_from_connection(
        &mut self,
        connection: &Connection,
        edge_id: impl Into<SharedString>,
    ) {
        let mut edge = FlowEdge::new(
            edge_id,
            connection.source.clone(),
            connection.target.clone(),
        );
        if let Some(ref sh) = connection.source_handle {
            edge.source_handle = Some(sh.clone());
        }
        if let Some(ref th) = connection.target_handle {
            edge.target_handle = Some(th.clone());
        }
        edge.color = self.get_node(&connection.source).and_then(|node| {
            node.handles
                .iter()
                .find(|h| h.handle_type == HandleType::Source && h.id == edge.source_handle)
                .and_then(|handle| handle.color)
        });
        // Inputs accept one wire; reconnecting replaces it in the same gesture.
        self.edges.retain(|existing| {
            existing.target != edge.target || existing.target_handle != edge.target_handle
        });
        self.edges.push(edge);
    }
}
