//! Contextual workflow commands. The canvas owns selection and geometry; EditorCore owns wires.
use super::*;
use gpui_kit::component::menu::PopupMenu;
use rawweave_graph::{Graph, GraphEdge, GraphError, GraphNode};
use rawweave_node_api::NodeDescriptor;
use rawweave_project::{EditorCore, ProjectError, types_compatible};
use std::rc::Rc;

#[derive(Clone, Default, PartialEq, Eq)]
struct GraphSelection {
    nodes: Vec<(CoreNodeId, bool)>,
    wires: Vec<(GraphEdge, bool)>,
}

impl GraphSelection {
    fn read(state: &FlowState) -> Self {
        Self {
            nodes: state.nodes.iter().filter(|node| node.selected)
                .map(|node| (CoreNodeId::from(node.id.as_ref()), node.deletable)).collect(),
            wires: state.edges.iter().filter(|edge| edge.selected)
                .filter_map(|edge| Some((view_wire(edge)?, edge.deletable))).collect(),
        }
    }

    fn single_node(&self) -> Option<&CoreNodeId> {
        match self.nodes.as_slice() {
            [(id, _)] => Some(id),
            _ => None,
        }
    }
}

fn view_wire(edge: &FlowEdge) -> Option<GraphEdge> {
    Some(GraphEdge {
        from_node: CoreNodeId::from(edge.source.as_ref()),
        from_port: edge.source_handle.as_deref()?.into(),
        to_node: CoreNodeId::from(edge.target.as_ref()),
        to_port: edge.target_handle.as_deref()?.into(),
    })
}

fn remove_wire(editor: &mut EditorCore, edge: &GraphEdge) -> Result<(), ProjectError> {
    editor.disconnect(edge.from_node.as_str(), &edge.from_port, edge.to_node.as_str(), &edge.to_port)
}

fn input_driver<'a>(graph: &'a Graph, node: &CoreNodeId, port: &str) -> Option<&'a GraphEdge> {
    graph.edges().iter().find(|edge| &edge.to_node == node && edge.to_port == port)
}

#[derive(Clone, Copy)]
struct Port<'a> {
    id: &'a str,
    name: &'a str,
    kind: &'a str,
}

fn inputs(node: &GraphNode) -> impl Iterator<Item = Port<'_>> {
    node.descriptor.inputs.iter().map(|port| Port {
        id: &port.id, name: &port.name, kind: &port.data_type,
    }).chain(node.exposed_parameters.iter().filter_map(|id| {
        if node.descriptor.input(id).is_some() {
            return None;
        }
        let parameter = node.descriptor.parameter(id)?;
        Some(Port {
            id,
            name: &parameter.name,
            kind: match parameter.parameter_type {
                ParameterType::Float => "value.Float",
                ParameterType::Integer => "value.Integer",
                ParameterType::Boolean => "value.Boolean",
                ParameterType::String => "value.String",
            },
        })
    }))
}

fn outputs(node: &GraphNode) -> impl Iterator<Item = Port<'_>> {
    node.descriptor.outputs.iter().map(|port| Port {
        id: &port.id, name: &port.name, kind: &port.data_type,
    })
}

#[derive(Clone, Copy)]
enum PortDirection {
    Input,
    Output,
}

// A connection cannot go from a descendant back to this node's input, nor from
// this node's output to an ancestor. Compute each set once when opening Ports.
fn reachable<'a>(graph: &'a Graph, start: &'a CoreNodeId, backwards: bool) -> BTreeSet<&'a CoreNodeId> {
    let mut neighbors = BTreeMap::<_, Vec<_>>::new();
    for edge in graph.edges() {
        let (a, b) = if backwards { (&edge.to_node, &edge.from_node) } else { (&edge.from_node, &edge.to_node) };
        neighbors.entry(a).or_default().push(b);
    }
    let mut visited = BTreeSet::new();
    let mut pending = vec![start];
    while let Some(node) = pending.pop() {
        if visited.insert(node) && let Some(next) = neighbors.get(node) {
            pending.extend(next.iter().copied());
        }
    }
    visited
}

fn connect_replacing(editor: &mut EditorCore, edge: &GraphEdge) -> Result<(), ProjectError> {
    let graph = editor.graph();
    if let Some(driver) = input_driver(graph, &edge.to_node, &edge.to_port) {
        if driver == edge {
            return Ok(());
        }
        // Validate before touching the occupied input. EditorCore also validates
        // the actual connection below, using the same compatibility predicate.
        let source = graph.node(&edge.from_node).ok_or_else(|| GraphError::MissingNode(edge.from_node.clone()))?;
        let actual = source.descriptor.output(&edge.from_port).ok_or_else(|| GraphError::MissingPort {
            node: edge.from_node.clone(), port: edge.from_port.clone(),
        })?;
        let target = graph.node(&edge.to_node).ok_or_else(|| GraphError::MissingNode(edge.to_node.clone()))?;
        let expected = inputs(target).find(|port| port.id == edge.to_port).ok_or_else(|| GraphError::MissingPort {
            node: edge.to_node.clone(), port: edge.to_port.clone(),
        })?;
        if !types_compatible(expected.kind, &actual.data_type) {
            return Err(GraphError::TypeMismatch { expected: expected.kind.into(), actual: actual.data_type.clone() }.into());
        }
        if reachable(graph, &edge.to_node, false).contains(&edge.from_node) {
            return Err(GraphError::CycleDetected.into());
        }
        let driver = driver.clone();
        remove_wire(editor, &driver)?;
    }
    editor.connect(edge.from_node.as_str(), &edge.from_port, edge.to_node.as_str(), &edge.to_port)
}

#[derive(Clone, PartialEq, Eq)]
enum LibraryAnchor {
    Node(CoreNodeId),
    Wire(GraphEdge),
}

impl LibraryAnchor {
    fn source(&self) -> &CoreNodeId {
        match self {
            Self::Node(node) => node,
            Self::Wire(edge) => &edge.from_node,
        }
    }
}

pub(super) struct LibraryGraphContext {
    anchor: LibraryAnchor,
    guard: GraphActionGuard,
    // Computed once per visible library, not once per row.
    source_ports: Vec<(String, String)>,
    target_type: Option<String>,
}

#[derive(Clone, Copy)]
struct LibraryPair<'a> {
    source_port: &'a str,
    input: &'a str,
    output: Option<&'a str>,
}

impl LibraryGraphContext {
    fn pairs<'a>(&'a self, descriptor: &'a NodeDescriptor) -> impl Iterator<Item = LibraryPair<'a>> {
        self.source_ports.iter().flat_map(move |(source_port, source_type)| {
            descriptor.inputs.iter()
                .filter(move |input| types_compatible(&input.data_type, source_type))
                .flat_map(move |input| {
                    let target = self.target_type.as_deref();
                    target.is_none().then_some(None).into_iter().chain(
                        descriptor.outputs.iter().filter_map(move |output| {
                            target.filter(|target| types_compatible(target, &output.data_type))
                                .map(|_| Some(output.id.as_str()))
                        }),
                    ).map(move |output| LibraryPair { source_port, input: &input.id, output })
                })
        })
    }
}

fn add_wired_node(editor: &mut EditorCore, id: &str, kind: &str, anchor: &LibraryAnchor, ports: LibraryPair<'_>) -> Result<(), ProjectError> {
    editor.add_node(id, kind)?;
    editor.connect(anchor.source().as_str(), ports.source_port, id, ports.input)?;
    if let LibraryAnchor::Wire(edge) = anchor {
        let output = ports.output.ok_or_else(|| GraphError::MissingPort {
            node: CoreNodeId::from(id), port: "output".into(),
        })?;
        remove_wire(editor, edge)?;
        editor.connect(id, output, edge.to_node.as_str(), &edge.to_port)?;
    }
    Ok(())
}

impl Editor {
    fn selection_is_current(&self, revision: u64, selection: &GraphSelection, cx: &App) -> bool {
        self.session.editor.graph().revision() == revision && GraphSelection::read(self.flow_state.read(cx)) == *selection
    }

    fn stale_graph_action(&mut self, cx: &mut Context<Self>) {
        self.status = tr(self.workspace.locale, "Selection or workflow changed; reopen the action").into();
        cx.notify();
    }

    // Stage only explicit edits. Failed or unchanged edits never publish an
    // EditorCore, touch the layout or create an Undo entry.
    fn graph_transaction(&mut self, edit: impl FnOnce(&mut EditorCore) -> Result<(), ProjectError>, cx: &mut Context<Self>) -> bool {
        let before = match self.document() {
            Ok(document) => document,
            Err(error) => {
                self.status = error;
                cx.notify();
                return false;
            }
        };
        let mut candidate = self.session.editor.clone();
        if let Err(error) = edit(&mut candidate) {
            self.status = error.to_string();
            cx.notify();
            return false;
        }
        if candidate.graph().revision() == self.session.editor.graph().revision() {
            return false;
        }
        self.session.editor = candidate;
        self.session.reconcile_target();
        self.remember(before);
        true
    }

    fn show_graph_edit(&mut self, selection: &GraphSelection, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.selected.take();
        self.selected = previous.as_ref().filter(|selected| {
            selection.nodes.iter().any(|(id, _)| id.as_str() == selected.as_str())
        }).cloned().or_else(|| selection.nodes.first().map(|(id, _)| id.to_string()));
        if self.selected != previous {
            self.rebuild_fields(window, cx);
        }
        self.rebuild_flow(cx);
        if selection.nodes.len() > 1 || !selection.wires.is_empty() {
            self.flow_state.update(cx, |state, _| {
                for node in &mut state.nodes {
                    node.selected = selection.nodes.iter().any(|(id, _)| id.as_str() == node.id.as_ref());
                }
                for edge in &mut state.edges {
                    edge.selected = selection.wires.iter().any(|(wire, _)| {
                        wire.from_node.as_str() == edge.source.as_ref()
                            && wire.to_node.as_str() == edge.target.as_ref()
                            && Some(wire.from_port.as_str()) == edge.source_handle.as_deref()
                            && Some(wire.to_port.as_str()) == edge.target_handle.as_deref()
                    });
                }
            });
        }
        self.request_preview(window, cx);
        cx.notify();
    }

    pub(super) fn connect_canvas_ports(&mut self, from_node: &str, from_port: &str, to_node: &str, to_port: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_canvas_move(window, cx);
        let edge = GraphEdge {
            from_node: CoreNodeId::from(from_node), from_port: from_port.into(),
            to_node: CoreNodeId::from(to_node), to_port: to_port.into(),
        };
        if input_driver(self.session.editor.graph(), &edge.to_node, to_port) == Some(&edge) {
            return;
        }
        let selection = GraphSelection::read(self.flow_state.read(cx));
        if self.graph_transaction(|candidate| connect_replacing(candidate, &edge), cx) {
            self.reset_parameter_fallback(to_node, to_port, window, cx);
            self.show_graph_edit(&selection, window, cx);
        }
    }

    pub(super) fn wire_delete_button(&self, edge: &FlowEdge, cx: &mut Context<Self>) -> AnyElement {
        let Some(wire) = view_wire(edge) else {
            return div().into_any_element();
        };
        let label = tr(self.workspace.locale, "Disconnect");
        Button::new("delete-hovered-wire")
            .small()
            .compact()
            .size_full()
            .rounded(t::RADIUS)
            .bg(rgb(t::BENCH_SUNK))
            .border_color(rgb(t::WAX_RED_DIM))
            .icon(Icon::default().path("icons/trash.svg").text_color(rgb(t::WAX_RED_INK)))
            .tooltip(label)
            .accessibility_label(label)
            .tab_stop(false)
            .on_click(cx.listener(move |editor, _, window, cx| {
                editor.finish_canvas_move(window, cx);
                if !editor.session.editor.graph().edges().contains(&wire) {
                    return;
                }
                if editor.graph_transaction(|candidate| remove_wire(candidate, &wire), cx) {
                    editor.reset_parameter_fallback(wire.to_node.as_str(), &wire.to_port, window, cx);
                    let mut selection = GraphSelection::read(editor.flow_state.read(cx));
                    selection.wires.retain(|(selected, _)| selected != &wire);
                    editor.show_graph_edit(&selection, window, cx);
                    window.focus(&editor.focus, cx);
                }
            }))
            .into_any_element()
    }

    pub(super) fn delete_graph_selection(&mut self, wires_only: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_canvas_move(window, cx);
        let selection = GraphSelection::read(self.flow_state.read(cx));
        self.delete_graph_targets(selection, !wires_only, true, window, cx);
    }

    fn delete_graph_targets(&mut self, mut selection: GraphSelection, nodes: bool, wires: bool, window: &mut Window, cx: &mut Context<Self>) {
        let removed: BTreeSet<_> = selection.nodes.iter()
            .filter(|(_, deletable)| nodes && *deletable).map(|(id, _)| id.clone()).collect();
        let incident = |wire: &GraphEdge| removed.contains(&wire.from_node) || removed.contains(&wire.to_node);
        if removed.is_empty() && !(wires && selection.wires.iter().any(|(_, deletable)| *deletable)) {
            return;
        }
        let reset_ports = self.selected.as_deref().filter(|id| {
            !removed.iter().any(|removed| removed.as_str() == *id)
        }).map(|id| {
            let mut ports: BTreeSet<_> = self.session.editor.graph().edges().iter()
                .filter(|wire| wire.to_node.as_str() == id && removed.contains(&wire.from_node))
                .map(|wire| wire.to_port.clone()).collect();
            if wires {
                ports.extend(selection.wires.iter()
                    .filter(|(wire, deletable)| *deletable && wire.to_node.as_str() == id)
                    .map(|(wire, _)| wire.to_port.clone()));
            }
            (id.to_owned(), ports)
        });
        if self.graph_transaction(|candidate| {
            for (wire, deletable) in &selection.wires {
                if wires && *deletable && !incident(wire) {
                    remove_wire(candidate, wire)?;
                }
            }
            for id in &removed {
                candidate.remove_node(id.as_str())?;
            }
            Ok(())
        }, cx) {
            for id in &removed {
                self.layout.remove(id.as_str());
            }
            if let Some((node, ports)) = reset_ports {
                for port in ports {
                    self.reset_parameter_fallback(&node, &port, window, cx);
                }
            }
            selection.nodes.retain(|(id, _)| !removed.contains(id));
            selection.wires.retain(|(wire, deletable)| !(wires && *deletable || incident(wire)));
            self.show_graph_edit(&selection, window, cx);
        }
    }
}

struct GraphActionGuard {
    selection: GraphSelection,
    revision: u64,
    source_generation: u64,
}

struct GraphLabels<'a> {
    nodes: BTreeMap<&'a str, &'a str>,
    locale: Locale,
}

impl<'a> GraphLabels<'a> {
    fn new(state: &'a FlowState, locale: Locale) -> Self {
        Self {
            nodes: state.nodes.iter().map(|node| (node.id.as_ref(), node.label.as_ref())).collect(),
            locale,
        }
    }

    fn node(&self, id: &CoreNodeId) -> &str {
        self.nodes.get(id.as_str()).copied().unwrap_or_else(|| tr(self.locale, "Unavailable node"))
    }

    fn port(&self, port: Port<'_>) -> String {
        port_caption(tr(self.locale, port.name), port.kind)
    }

    fn endpoint(&self, graph: &Graph, node: &CoreNodeId, id: &str, direction: PortDirection) -> String {
        let port = graph.node(node).and_then(|node| match direction {
            PortDirection::Input => inputs(node).find(|port| port.id == id),
            PortDirection::Output => outputs(node).find(|port| port.id == id),
        }).map_or_else(|| id.to_owned(), |port| self.port(port));
        format!("{} · {port}", self.node(node))
    }

    fn wire(&self, graph: &Graph, edge: &GraphEdge) -> String {
        message(self.locale, "{from} to {to}", &[
            ("from", &self.endpoint(graph, &edge.from_node, &edge.from_port, PortDirection::Output)),
            ("to", &self.endpoint(graph, &edge.to_node, &edge.to_port, PortDirection::Input)),
        ])
    }
}

impl Editor {
    fn graph_action_guard(&self, selection: GraphSelection) -> GraphActionGuard {
        GraphActionGuard {
            selection,
            revision: self.session.editor.graph().revision(),
            source_generation: self.source_generation,
        }
    }

    fn graph_action_is_current(&self, guard: &GraphActionGuard, cx: &App) -> bool {
        self.source_generation == guard.source_generation
            && self.selection_is_current(guard.revision, &guard.selection, cx)
    }

    pub(super) fn graph_selection_actions(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = self.flow_state.read(cx);
        let selection = GraphSelection::read(state);
        let no_selection = selection.nodes.is_empty() && selection.wires.is_empty();
        let has_nodes = !state.nodes.is_empty();
        if no_selection && !has_nodes {
            return div().into_any_element();
        }
        let locale = self.workspace.locale;
        let counts = (!no_selection).then(|| format!(
            "{} {} · {} {}",
            selection.nodes.len(),
            tr(locale, if selection.nodes.len() == 1 { "node" } else { "nodes" }),
            selection.wires.len(),
            tr(locale, if selection.wires.len() == 1 { "link" } else { "links" }),
        ));
        let focused_name = selection.single_node().and_then(|id| {
            state.nodes.iter().find(|node| node.id.as_ref() == id.as_str())
                .map(|node| node.label.clone())
        });
        let has_ports = selection.single_node().and_then(|id| self.session.editor.graph().node(id))
            .is_some_and(|node| inputs(node).next().is_some() || outputs(node).next().is_some());
        let has_deletable_wire = selection.wires.iter().any(|(_, deletable)| *deletable);
        let guard = Rc::new(self.graph_action_guard(selection));
        let weak = cx.entity().downgrade();
        let section = div().id("graph-selection-actions").h_flex().min_w_0().gap_1().items_center()
            .children(counts.map(|counts| div().flex_shrink_0().font_family(t::Face::Readout.family())
                .text_size(t::Face::Readout.size()).text_color(rgb(t::BENCH_INK_DIM)).child(counts)))
            .children(focused_name.map(|name| div().min_w_0().text_ellipsis()
                .font_family(t::Face::Body.family()).text_size(t::Face::Body.size())
                .text_color(rgb(t::BENCH_INK_BODY)).child(name)));
        // Keep one focusable trigger mounted through both steps. After choosing
        // a node the menu restores focus here, so Enter can open that node's ports.
        let section = section.when(has_nodes, |section| {
            let guard = guard.clone();
            let weak = weak.clone();
            let (label, hint) = if has_ports {
                ("Ports", "Choose a port, then a compatible destination")
            } else {
                ("Choose node", "Select a node to connect its ports")
            };
            section.child(
                Button::new("graph-ports").small().compact().flex_shrink_0().tab_stop(true)
                    .track_focus(&self.graph_ports_focus)
                    .label(tr(locale, label)).tooltip(tr(locale, hint))
                    .dropdown_menu(move |menu, window, cx| {
                        let Some(editor) = weak.upgrade() else { return menu };
                        let editor = editor.read(cx);
                        if !has_ports {
                            return editor.starting_node_menu(menu, &guard, &weak, cx);
                        }
                        let Some(ports) = editor.port_choices(&guard, cx) else {
                            return menu.label(tr(locale, "Selection or workflow changed; reopen the action"));
                        };
                        render_port_picker(menu, ports, locale, &guard, &weak, window, cx)
                    }),
            )
        });
        if no_selection {
            return section.into_any_element();
        }
        let action_guard = guard.clone();
        let action_owner = weak.clone();
        let section = section.child(Button::new("graph-node-actions").small().compact().flex_shrink_0()
            .label(tr(locale, "Actions")).accessibility_label(tr(locale, "Selection actions"))
            .dropdown_menu(move |menu, _, cx| {
                let Some(editor) = action_owner.upgrade() else { return menu };
                editor.read(cx).selection_menu(menu, &action_guard, &action_owner, cx)
            }));
        section.when(has_deletable_wire, |section| {
            section.child(Button::new("disconnect-selection").small().compact().flex_shrink_0()
                .label(tr(locale, "Disconnect"))
                .tooltip(tr(locale, "Remove selected connections; keep their nodes"))
                .on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |editor, cx| {
                        if editor.graph_action_is_current(&guard, cx) {
                            editor.delete_graph_selection(true, window, cx);
                        } else {
                            editor.stale_graph_action(cx);
                        }
                    });
                }))
        }).into_any_element()
    }

    fn starting_node_menu(&self, mut menu: PopupMenu, guard: &Rc<GraphActionGuard>, weak: &WeakEntity<Editor>, cx: &App) -> PopupMenu {
        let locale = self.workspace.locale;
        if !self.graph_action_is_current(guard, cx) {
            return menu.label(tr(locale, "Selection or workflow changed; reopen the action"));
        }
        let mut count = 0;
        for node in &self.flow_state.read(cx).nodes {
            if !node.connectable || node.hidden || node.handles.is_empty() {
                continue;
            }
            count += 1;
            let id = node.id.clone();
            let weak = weak.clone();
            let guard = guard.clone();
            menu = menu.item(PopupMenuItem::new(node.label.clone()).on_click(move |_, window, cx| {
                let _ = weak.update(cx, |editor, cx| {
                    if editor.graph_action_is_current(&guard, cx) {
                        editor.jump_to_node(id.as_ref(), window, cx);
                        let focus = editor.graph_ports_focus.clone();
                        window.defer(cx, move |window, cx| window.focus(&focus, cx));
                    } else {
                        editor.stale_graph_action(cx);
                    }
                });
            }));
        }
        if count == 0 {
            menu = menu.label(tr(locale, "No nodes with ports"));
        }
        menu.scrollable(count > 16)
    }

    fn selection_menu(&self, mut menu: PopupMenu, guard: &Rc<GraphActionGuard>, weak: &WeakEntity<Editor>, cx: &App) -> PopupMenu {
        let locale = self.workspace.locale;
        if !self.graph_action_is_current(guard, cx) {
            return menu.label(tr(locale, "Selection or workflow changed; reopen the action"));
        }
        let labels = GraphLabels::new(self.flow_state.read(cx), locale);
        let selection = &guard.selection;
        let nodes: Vec<_> = selection.nodes.iter().filter(|(_, deletable)| *deletable).collect();
        let wires: Vec<_> = selection.wires.iter().filter(|(_, deletable)| *deletable).collect();

        if let Some(id) = selection.single_node() {
            let id = id.clone();
            let guard = guard.clone();
            let weak = weak.clone();
            menu = menu.item(PopupMenuItem::new(tr(locale, "Focus node")).on_click(move |_, window, cx| {
                let _ = weak.update(cx, |editor, cx| {
                    if editor.graph_action_is_current(&guard, cx) {
                        editor.jump_to_node(id.as_str(), window, cx);
                    } else {
                        editor.stale_graph_action(cx);
                    }
                });
            }));
        }
        let deletion_item = |label: String, nodes: bool, wires: bool| {
            let guard = guard.clone();
            let weak = weak.clone();
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                let _ = weak.update(cx, |editor, cx| {
                    editor.finish_canvas_move(window, cx);
                    if editor.graph_action_is_current(&guard, cx) {
                        editor.delete_graph_targets(guard.selection.clone(), nodes, wires, window, cx);
                    } else {
                        editor.stale_graph_action(cx);
                    }
                });
            })
        };
        if !nodes.is_empty() {
            let title = if let [(id, _)] = nodes.as_slice() {
                message(locale, "Delete {node}", &[("node", labels.node(id))])
            } else {
                message(locale, "Delete {count} selected nodes", &[("count", &nodes.len().to_string())])
            };
            menu = menu.separator().item(deletion_item(title, true, false));
        }
        if !wires.is_empty() {
            let title = if let [(edge, _)] = wires.as_slice() {
                message(locale, "Disconnect {connection}", &[("connection", &labels.wire(self.session.editor.graph(), edge))])
            } else {
                message(locale, "Disconnect {count} selected links", &[("count", &wires.len().to_string())])
            };
            menu = menu.item(deletion_item(title, false, true));
        }
        if !nodes.is_empty() && !wires.is_empty() {
            menu = menu.item(deletion_item(tr(locale, "Delete selection").into(), true, true));
        }
        menu
    }

    fn port_choices(&self, guard: &GraphActionGuard, cx: &App) -> Option<Vec<PortMenu>> {
        let locale = self.workspace.locale;
        if !self.graph_action_is_current(guard, cx) {
            return None;
        }
        let id = guard.selection.single_node()?;
        let graph = self.session.editor.graph();
        let node = graph.node(id)?;
        let labels = GraphLabels::new(self.flow_state.read(cx), locale);
        let occupied: BTreeMap<_, _> = graph.edges().iter()
            .map(|edge| ((&edge.to_node, edge.to_port.as_str()), edge)).collect();
        let ancestors = reachable(graph, id, true);
        let descendants = reachable(graph, id, false);
        let mut ports = Vec::new();
        for (port, direction) in outputs(node).map(|port| (port, PortDirection::Output))
            .chain(inputs(node).map(|port| (port, PortDirection::Input))) {
            let title = message(locale, match direction {
                PortDirection::Input => "Input: {port}",
                PortDirection::Output => "Output: {port}",
            }, &[("port", &labels.port(port))]);
            let mut destinations = Vec::new();
            for other in graph.nodes().values() {
                let mut add = |source: (&CoreNodeId, Port<'_>), target: (&CoreNodeId, Port<'_>), other_port: Port<'_>| {
                    if !types_compatible(target.1.kind, source.1.kind) {
                        return;
                    }
                    let driver = occupied.get(&(target.0, target.1.id)).copied();
                    if driver.is_some_and(|edge| &edge.from_node == source.0 && edge.from_port == source.1.id) {
                        return;
                    }
                    let destination = format!("{} · {}", labels.node(&other.id), labels.port(other_port));
                    let title = match driver {
                        Some(edge) => message(locale, "{destination} (replaces {driver})", &[
                            ("destination", &destination),
                            ("driver", &labels.endpoint(graph, &edge.from_node, &edge.from_port, PortDirection::Output)),
                        ]),
                        None => destination,
                    };
                    destinations.push((title, GraphEdge {
                        from_node: source.0.clone(), from_port: source.1.id.into(),
                        to_node: target.0.clone(), to_port: target.1.id.into(),
                    }));
                };
                match direction {
                    PortDirection::Output if !ancestors.contains(&other.id) => {
                        for other_port in inputs(other) {
                            add((id, port), (&other.id, other_port), other_port);
                        }
                    }
                    PortDirection::Input if !descendants.contains(&other.id) => {
                        for other_port in outputs(other) {
                            add((&other.id, other_port), (id, port), other_port);
                        }
                    }
                    _ => {}
                }
            }
            ports.push(PortMenu { title, destinations });
        }
        Some(ports)
    }

    pub(super) fn library_graph_context(&self, cx: &App) -> Option<Rc<LibraryGraphContext>> {
        let selection = GraphSelection::read(self.flow_state.read(cx));
        let graph = self.session.editor.graph();
        let (anchor, source_ports, target_type) = match (selection.nodes.as_slice(), selection.wires.as_slice()) {
            ([(id, _)], []) => {
                let node = graph.node(id)?;
                let ports: Vec<_> = outputs(node).map(|port| (port.id.into(), port.kind.into())).collect();
                if ports.is_empty() {
                    return None;
                }
                (LibraryAnchor::Node(id.clone()), ports, None)
            }
            ([], [(edge, true)]) => {
                let source = graph.node(&edge.from_node)?.descriptor.output(&edge.from_port)?;
                let target = inputs(graph.node(&edge.to_node)?).find(|port| port.id == edge.to_port)?;
                (LibraryAnchor::Wire(edge.clone()), vec![(source.id.clone(), source.data_type.clone())], Some(target.kind.into()))
            }
            _ => return None,
        };
        Some(Rc::new(LibraryGraphContext { anchor, guard: self.graph_action_guard(selection), source_ports, target_type }))
    }

    pub(super) fn library_graph_actions(&self, descriptor: &NodeDescriptor, context: Option<&Rc<LibraryGraphContext>>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let context = context?;
        let mut pairs = context.pairs(descriptor);
        pairs.next()?;
        let ambiguous = pairs.next().is_some();
        let kind = SharedString::from(descriptor.type_id.clone());
        let locale = self.workspace.locale;
        let (action, id) = match &context.anchor {
            LibraryAnchor::Node(_) => ("Connect after", "library-connect-after"),
            LibraryAnchor::Wire(_) => ("Insert on wire", "library-insert-on-wire"),
        };
        let label = tr(locale, action);
        let button = Button::new(format!("{id}-{kind}")).small().compact().flex_shrink_0().label(label)
            .accessibility_label(format!("{label} · {}", tr(locale, &descriptor.name)));
        let context = context.clone();
        if !ambiguous {
            return Some(button.on_click(cx.listener(move |editor, _, window, cx| {
                editor.perform_library_action(&context, kind.as_ref(), None, window, cx);
            })).into_any_element());
        }
        let owner = cx.entity().downgrade();
        Some(button.dropdown_caret(true).dropdown_menu(move |mut menu, _, cx| {
            let Some(editor) = owner.upgrade() else { return menu };
            let editor = editor.read(cx);
            if !editor.graph_action_is_current(&context.guard, cx) {
                return menu.label(tr(locale, "Selection or workflow changed; reopen the action"));
            }
            let graph = editor.session.editor.graph();
            let registry = graph.registry();
            let Some(descriptor) = registry.descriptor(kind.as_ref()) else { return menu };
            let labels = GraphLabels::new(editor.flow_state.read(cx), locale);
            menu = menu.label(tr(locale, "Choose ports"));
            for ports in context.pairs(descriptor) {
                let Some(input) = descriptor.input(ports.input) else { continue };
                let input_caption = port_caption(tr(locale, &input.name), &input.data_type);
                let label = if let Some(output) = ports.output.and_then(|id| descriptor.output(id)) {
                    let output = port_caption(tr(locale, &output.name), &output.data_type);
                    message(locale, "Input: {input} · Output: {output}", &[("input", &input_caption), ("output", &output)])
                } else {
                    let source = labels.endpoint(graph, context.anchor.source(), ports.source_port, PortDirection::Output);
                    message(locale, "{from} to {to}", &[("from", &source), ("to", &input_caption)])
                };
                let source_port = ports.source_port.to_owned();
                let input = ports.input.to_owned();
                let output = ports.output.map(str::to_owned);
                let owner = owner.clone();
                let kind = kind.clone();
                let context = context.clone();
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    let _ = owner.update(cx, |editor, cx| {
                        let ports = LibraryPair { source_port: &source_port, input: &input, output: output.as_deref() };
                        editor.perform_library_action(&context, kind.as_ref(), Some(ports), window, cx);
                    });
                }));
            }
            menu.scrollable(true)
        }).into_any_element())
    }

    fn perform_library_action(&mut self, context: &LibraryGraphContext, kind: &str, requested: Option<LibraryPair<'_>>, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_canvas_move(window, cx);
        if !self.graph_action_is_current(&context.guard, cx) {
            self.stale_graph_action(cx);
            return;
        }
        let graph = self.session.editor.graph();
        let registry = graph.registry();
        let Some(descriptor) = registry.descriptor(kind) else {
            self.stale_graph_action(cx);
            return;
        };
        let mut pairs = context.pairs(descriptor);
        let ports = match requested {
            Some(requested) => pairs.find(|choice| choice.source_port == requested.source_port
                && choice.input == requested.input && choice.output == requested.output),
            None => pairs.next().filter(|_| pairs.next().is_none()),
        };
        let Some(ports) = ports else {
            self.stale_graph_action(cx);
            return;
        };
        let mut index = graph.nodes().len();
        let id = loop {
            let id = CoreNodeId::from(format!("node-{index}"));
            if graph.node(&id).is_none() {
                break id;
            }
            index += 1;
        };
        let position = self.wired_node_position(&context.anchor, cx);
        if self.graph_transaction(|candidate| add_wired_node(candidate, id.as_str(), kind, &context.anchor, ports), cx) {
            self.layout.insert(id.to_string(), position);
            self.pending_canvas_fit = false;
            self.show_graph_edit(&GraphSelection { nodes: vec![(id.clone(), true)], wires: Vec::new() }, window, cx);
            self.pending_canvas_focus = Some(id.to_string());
        }
    }

    fn wired_node_position(&self, anchor: &LibraryAnchor, cx: &App) -> (f32, f32) {
        let state = self.flow_state.read(cx);
        let bounds = |id: &CoreNodeId| {
            state.nodes.iter().find(|node| node.id.as_ref() == id.as_str()).map(|node| (
                node.position.x,
                node.position.y,
                node.measured_width.map_or(332.0, |width| width.as_f32()),
                node.measured_height.map_or(112.0, |height| height.as_f32()),
            ))
        };
        let (x, y, width, height) = bounds(anchor.source()).unwrap_or((40.0, 40.0, 332.0, 112.0));
        let (x, y) = match anchor {
            LibraryAnchor::Wire(edge) => {
                let (tx, ty, _, th) = bounds(&edge.to_node).unwrap_or((x + width, y, 332.0, 112.0));
                let right = x + width;
                if tx - right >= 332.0 + 64.0 {
                    ((right + tx - 332.0) / 2.0, (y + ty) / 2.0)
                } else {
                    ((x + tx) / 2.0, (y + height).max(ty + th) + 32.0)
                }
            }
            LibraryAnchor::Node(_) => (x + width + 48.0, y),
        };
        (x.clamp(-1e6, 1e6), y.clamp(-1e6, 1e6))
    }
}

struct PortMenu {
    title: String,
    destinations: Vec<(String, GraphEdge)>,
}

fn render_port_picker(
    mut menu: PopupMenu, ports: Vec<PortMenu>, locale: Locale,
    guard: &Rc<GraphActionGuard>, weak: &WeakEntity<Editor>,
    window: &mut Window, cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let scrollable = ports.len() > 16;
    for PortMenu { title, destinations } in ports {
        let guard = guard.clone();
        let weak = weak.clone();
        menu = menu.submenu(title, window, cx, move |mut submenu, _, _| {
            if destinations.is_empty() {
                return submenu.label(tr(locale, "No compatible destinations"));
            }
            for (title, edge) in &destinations {
                let guard = guard.clone();
                let weak = weak.clone();
                let edge = edge.clone();
                submenu = submenu.item(PopupMenuItem::new(title.clone()).on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |editor, cx| {
                        if editor.graph_action_is_current(&guard, cx) {
                            editor.connect_canvas_ports(edge.from_node.as_str(), &edge.from_port,
                                edge.to_node.as_str(), &edge.to_port, window, cx);
                        } else {
                            editor.stale_graph_action(cx);
                        }
                    });
                }));
            }
            submenu.scrollable(destinations.len() > 16)
        });
    }
    menu.scrollable(scrollable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image_wire(from: &str, to: &str) -> GraphEdge {
        GraphEdge {
            from_node: CoreNodeId::from(from),
            from_port: "image".into(),
            to_node: CoreNodeId::from(to),
            to_port: "image".into(),
        }
    }

    #[::core::prelude::v1::test]
    fn replacement_keeps_the_old_driver_if_the_new_wire_is_invalid() {
        let mut editor = EditorCore::new();
        for (id, kind) in [
            ("old", "core.image-input"),
            ("new", "core.image-input"),
            ("mid", "core.invert"),
            ("out", "core.output"),
        ] {
            editor.add_node(id, kind).unwrap();
        }
        connect_replacing(&mut editor, &image_wire("old", "mid")).unwrap();
        connect_replacing(&mut editor, &image_wire("mid", "out")).unwrap();
        let before = editor.save_workflow().unwrap();
        assert!(matches!(
            connect_replacing(&mut editor, &image_wire("out", "mid")),
            Err(ProjectError::Graph(GraphError::CycleDetected))
        ));
        assert!(matches!(
            connect_replacing(&mut editor, &GraphEdge {
                from_port: "missing".into(),
                ..image_wire("new", "mid")
            }),
            Err(ProjectError::Graph(GraphError::MissingPort { .. }))
        ));
        assert_eq!(editor.save_workflow().unwrap(), before);
        let replacement = image_wire("new", "mid");
        connect_replacing(&mut editor, &replacement).unwrap();
        assert_eq!(editor.graph().edges(), [image_wire("mid", "out"), replacement.clone()]);
        let revision = editor.graph().revision();
        connect_replacing(&mut editor, &replacement).unwrap();
        assert_eq!(editor.graph().revision(), revision);
    }

    #[::core::prelude::v1::test]
    fn library_candidates_keep_all_and_only_compatible_port_pairs() {
        use rawweave_node_api::PortDescriptor;

        let mut descriptor = NodeDescriptor::new("test.variants", "Variants");
        descriptor.inputs = vec![
            PortDescriptor::input("photo", "Photo", "core.Image", true),
            PortDescriptor::input("backup", "Backup", "core.Image", false),
            PortDescriptor::input("strength", "Strength", "value.Float", false),
        ];
        descriptor.outputs = vec![
            PortDescriptor::output("result", "Result", "core.Image"),
            PortDescriptor::output("copy", "Copy", "core.Image"),
            PortDescriptor::output("weight", "Weight", "value.Float"),
        ];
        let mut context = LibraryGraphContext {
            anchor: LibraryAnchor::Node(CoreNodeId::from("input")),
            guard: GraphActionGuard { selection: GraphSelection::default(), revision: 0, source_generation: 0 },
            source_ports: vec![("image".into(), "core.Image".into()), ("count".into(), "value.Integer".into())],
            target_type: None,
        };
        let simplify = |pair: LibraryPair<'_>| format!("{}/{}/{}", pair.source_port, pair.input, pair.output.unwrap_or("-"));
        assert_eq!(
            context.pairs(&descriptor).map(simplify).collect::<Vec<_>>(),
            ["image/photo/-", "image/backup/-", "count/strength/-"],
        );
        context.anchor = LibraryAnchor::Wire(image_wire("input", "output"));
        context.source_ports.pop();
        context.target_type = Some("core.Image".into());
        assert_eq!(
            context.pairs(&descriptor).map(simplify).collect::<Vec<_>>(),
            ["image/photo/result", "image/photo/copy", "image/backup/result", "image/backup/copy"],
        );
    }

    #[cfg(feature = "ui-tests")]
    mod headless {
        use super::*;
        use ::core::prelude::v1::test;
        use gpui_kit::test::{TestQueryExt, TestWindowExt};

        struct ActionFixture {
            editor: Entity<Editor>,
            _observe: Subscription,
        }

        impl Render for ActionFixture {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                self.editor.update(cx, |editor, cx| {
                    let registry = editor.session.editor.graph().registry();
                    let context = editor.library_graph_context(cx);
                    div().v_flex().items_start().p_2().gap_2()
                        .track_focus(&editor.focus)
                        .child(editor.graph_selection_actions(cx))
                        .children(editor.library_graph_actions(
                            registry.descriptor("core.invert").unwrap(), context.as_ref(), cx,
                        ))
                        .children(editor.library_graph_actions(
                            registry.descriptor("core.switch").unwrap(), context.as_ref(), cx,
                        ))
                })
            }
        }

        fn action_window(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Editor>) {
            cx.update(gpui_kit::init);
            cx.update(configure_theme);
            let (window, fixture) = cx.update(|cx| gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Point::default(), size: size(px(960.0), px(720.0)),
                    })),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let editor = cx.new(|cx| {
                        let mut editor = Editor::new(window, cx);
                        editor.preferences_file = None;
                        editor.workspace = Workspace::default();
                        editor.pending_canvas_fit = false;
                        editor
                    });
                    cx.new(|cx| ActionFixture {
                        _observe: cx.observe(&editor, |_, _, cx| cx.notify()),
                        editor,
                    })
                },
            ).unwrap());
            let editor = cx.update(|cx| fixture.read(cx).editor.clone());
            (window, editor)
        }

        #[gpui_kit::test]
        fn port_picker_works_using_only_the_keyboard_from_an_unselected_graph(cx: &mut TestAppContext) {
            let (window, editor) = action_window(cx);
            cx.update_window(window, |_, window, cx| {
                editor.update(cx, |editor, cx| {
                    editor.session.editor.add_node("input", "core.image-input").unwrap();
                    editor.session.editor.add_node("output", "core.output").unwrap();
                    editor.rebuild_flow(cx);
                    cx.notify();
                });
                window.render_frame(cx);
                assert!(editor.read(cx).focus.is_focused(window));
                window.press("tab", cx);
                assert_eq!(window.find("graph-ports").label(), Some("Choose node"));
                assert_eq!(window.find("graph-ports").focused(), Some(true));
                for key in ["enter", "down", "enter"] {
                    window.press(key, cx);
                }
                assert_eq!(editor.read(cx).selected.as_deref(), Some("input"));
            }).unwrap();
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                assert_eq!(window.find("graph-ports").focused(), Some(true));
                for key in ["enter", "down", "enter", "enter"] {
                    window.press(key, cx);
                }
                assert_eq!(editor.read(cx).session.editor.graph().edges(), [image_wire("input", "output")]);
                assert_eq!(editor.read(cx).undo.len(), 1);
            }).unwrap();
        }

        #[gpui_kit::test]
        fn library_wire_insertion_and_ambiguous_connect_after_each_undo_as_one_edit(cx: &mut TestAppContext) {
            let (window, editor) = action_window(cx);
            cx.update_window(window, |_, window, cx| {
                editor.update(cx, |editor, cx| {
                    editor.session.editor.reset_ordinary_image_graph().unwrap();
                    editor.rebuild_flow(cx);
                    editor.flow_state.update(cx, |state, _| state.edges[0].selected = true);
                    cx.notify();
                });
                let before = editor.read(cx).document().unwrap();
                window.render_frame(cx);
                window.click("library-insert-on-wire-core.invert", cx);
                let graph = editor.read(cx).session.editor.graph();
                assert_eq!(graph.edges(), [image_wire("input", "node-2"), image_wire("node-2", "output")]);
                assert_eq!(editor.read(cx).undo.len(), 1);
                editor.update(cx, |editor, cx| {
                    editor.history(false, window, cx);
                    assert_eq!(editor.document().unwrap(), before);
                    editor.select_canvas_node("input", window, cx);
                });
                window.render_frame(cx);
                window.click("library-connect-after-core.switch", cx);
                assert!(window.find_by_label("Image Input · Image to False · Any").visible());
                assert!(window.find_by_label("Image Input · Image to True · Any").visible());
                for key in ["down", "down", "enter"] {
                    window.press(key, cx);
                }
                assert_eq!(editor.read(cx).session.editor.graph().edges(), [
                    image_wire("input", "output"),
                    GraphEdge { to_port: "false".into(), ..image_wire("input", "node-2") },
                ]);
                assert_eq!(editor.read(cx).undo.len(), 1);
                editor.update(cx, |editor, cx| editor.history(false, window, cx));
                assert_eq!(editor.read(cx).document().unwrap(), before);
            }).unwrap();
        }

        #[gpui_kit::test]
        fn stale_wire_and_invalid_library_choice_leave_the_document_unchanged(cx: &mut TestAppContext) {
            let (window, editor) = action_window(cx);
            cx.update_window(window, |_, window, cx| editor.update(cx, |editor, cx| {
                editor.session.editor.reset_ordinary_image_graph().unwrap();
                editor.rebuild_flow(cx);
                editor.flow_state.update(cx, |state, _| state.edges[0].selected = true);
                let context = editor.library_graph_context(cx).unwrap();
                let before = editor.document().unwrap();
                editor.perform_library_action(
                    &context, "core.invert",
                    Some(LibraryPair { source_port: "image", input: "image", output: Some("missing") }),
                    window, cx,
                );
                assert_eq!(editor.document().unwrap(), before);
                assert!(editor.flow_state.read(cx).edges[0].selected);
                editor.select_canvas_node("input", window, cx);
                editor.perform_library_action(&context, "core.invert", None, window, cx);
                assert_eq!(editor.document().unwrap(), before);
                assert_eq!(editor.selected.as_deref(), Some("input"));
                assert!(editor.undo.is_empty());
            })).unwrap();
        }

        #[gpui_kit::test]
        fn named_node_delete_does_not_delete_an_unrelated_selected_wire(cx: &mut TestAppContext) {
            let (window, editor) = action_window(cx);
            cx.update_window(window, |_, window, cx| {
                editor.update(cx, |editor, cx| {
                    editor.session.editor.reset_ordinary_image_graph().unwrap();
                    editor.session.editor.add_node("loose", "core.invert").unwrap();
                    editor.rebuild_flow(cx);
                    editor.select_canvas_node("loose", window, cx);
                    editor.flow_state.update(cx, |state, _| state.edges[0].selected = true);
                    cx.notify();
                });
                let before = editor.read(cx).document().unwrap();
                window.render_frame(cx);
                window.click("graph-node-actions", cx);
                assert!(window.find_by_label("Delete Invert").visible());
                assert!(window.find_by_label("Disconnect Image Input · Image to Output · Image").visible());
                for key in ["down", "down", "enter"] {
                    window.press(key, cx);
                }
                {
                    let editor = editor.read(cx);
                    assert!(editor.session.editor.graph().node(&CoreNodeId::from("loose")).is_none());
                    assert_eq!(editor.session.editor.graph().edges(), [image_wire("input", "output")]);
                    assert!(editor.flow_state.read(cx).edges[0].selected);
                    assert!(!editor.layout.contains_key("loose"));
                    assert_eq!(editor.undo.len(), 1);
                }
                editor.update(cx, |editor, cx| editor.history(false, window, cx));
                assert_eq!(editor.read(cx).document().unwrap(), before);
            }).unwrap();
        }
    }
}
