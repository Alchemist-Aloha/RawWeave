//! Controls live in the node graph; all edits use the authoritative editor/history paths.
use super::*;
use rawweave_gpui::i18n::tr;

pub(super) const WORKING_ZOOM: f32 = 0.65;

impl Editor {
    fn parameter_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let locale = self.workspace.locale;
        let visible_fields = self.fields.iter().enumerate()
            .filter(|(_, field)| !field.draft.ux.advanced || self.show_advanced);
        let exact_field = |field: &Field| {
            field.draft.descriptor.parameter_type != ParameterType::Boolean
                && field.draft.ux.options.is_empty()
        };
        let help = || div()
            .font_family(t::Face::Body.family())
            .text_size(t::Face::Body.size())
            .text_color(rgb(t::BENCH_INK_DIM));
        let range = || div()
            .font_family(t::Face::Readout.family())
            .text_size(t::Face::Readout.size())
            .text_color(rgb(t::BENCH_INK_DIM));
        let graph = self.session.editor.graph();
        div()
                                    .id("parameters")
                                    .test_support()
                                    .w_full()
                                    .min_w_0()
                                    .min_h_0()
                                    .overflow_x_hidden()
                                    .overflow_y_scroll()
                                    .v_flex()
                                    .p_3()
                                    .gap_2()
                                    .child(div().font_weight(FontWeight::BOLD).child(tr(self.workspace.locale, "Parameters")))
                                    .when(self.fields.iter().any(|field|field.draft.ux.advanced),|view|view.child(Button::new("advanced-parameters").label(if self.show_advanced {tr(self.workspace.locale, "Hide Advanced")} else {tr(self.workspace.locale, "Show Advanced")}).on_click(cx.listener(|this,_,window,cx|{window.focus(&this.focus,cx);this.show_advanced = !this.show_advanced;cx.notify();}))))
                                    .when(visible_fields.clone().any(|(_, field)| exact_field(field)), |view| {
                                        view.child(help().child(tr(locale, "Exact fields: Enter or click away to apply. Escape cancels.")))
                                    })
                                    .children(visible_fields.map(|(index,field)| {
                                        let ux = &field.draft.ux;
                                        let driver = self.selected.as_ref().and_then(|id| {
                                            graph.edges().iter().find(|edge| edge.to_node.as_str() == id
                                                && edge.to_port == field.draft.descriptor.id)
                                        });
                                        let editable = driver.is_none() || self.fallback_fields.contains(&index);
                                        let boolean = field.draft.descriptor.parameter_type == ParameterType::Boolean;
                                        let points = if editable && ux.point_curve {
                                            curve_points(field.draft.text(), ux.scalar_curve).ok()
                                        } else { None };
                                        let control = editable.then(|| if boolean {
                                            Checkbox::new(("boolean",index)).label(tr(locale, &ux.name).to_owned())
                                                .checked(matches!(field.draft.committed(),ParameterValue::Boolean(true)))
                                                .on_click(cx.listener(move |this,value,window,cx|this.choose_field(index,ParameterValue::Boolean(*value),window,cx))).into_any_element()
                                        } else if !ux.options.is_empty() {
                                            let options=ux.options.clone();let current=field.draft.text().to_owned();let weak=cx.entity().downgrade();
                                            let label=options.iter().find(|(value,_)|value==&current).map(|(_,label)|label.clone()).unwrap_or_else(||current.clone());
                                            Button::new(("choice",index)).label(label).dropdown_menu(move |mut menu,_,_| {
                                                for (value,label) in &options {let value=value.clone();let weak=weak.clone();menu=menu.item(PopupMenuItem::new(label.clone()).checked(value==current).on_click(move |_,window,cx|{let _=weak.update(cx,|this,cx|this.choose_field(index,ParameterValue::String(value.clone()),window,cx));}));}menu
                                            }).into_any_element()
                                        } else {match &field.state {AnyInputState::Input(state)=>Input::new(state).into_any_element(),AnyInputState::Textarea(state)=>Textarea::new(state).into_any_element(),_=>div().child("Unsupported parameter field").into_any_element()}});
                                        div().v_flex().gap_1().border_b_1().border_color(rgb(t::BENCH_LINE)).pb_2()
                                            .capture_key_down(cx.listener(move |this,event:&KeyDownEvent,window,cx| {
                                                let text_focused=this.fields.get(index).is_some_and(|field|field.state.focus_handle(cx).is_focused(window));
                                                if !text_focused {return;}
                                                if event.keystroke.key=="escape" {this.cancel_field(index,window,cx);cx.stop_propagation();}
                                                else if matches!(event.keystroke.key.as_str(),"up"|"down") && !event.keystroke.modifiers.control && !event.keystroke.modifiers.platform
                                                    && let Some(field)=this.fields.get_mut(index) && field.draft.numeric() {
                                                        field.stepping = true;
                                                        let multiplier=if event.keystroke.key=="up" {1.0} else {-1.0};
                                                        field.error=field.draft.step(multiplier).err();let text=field.draft.text().to_owned();
                                                        if let Some(input)=field.state.as_input() {input.update(cx,|input,cx|input.replace_all(text,window,cx));}cx.stop_propagation();cx.notify();
                                                }
                                            }))
                                            .on_key_up(cx.listener(move |this,event:&KeyUpEvent,window,cx|{if matches!(event.keystroke.key.as_str(),"up"|"down") && this.fields.get(index).is_some_and(|field|field.stepping) {this.commit_field(index,window,cx);}}))
                                            .child(div().h_flex().items_center().flex_wrap().gap_2()
                                                    .child(
                                                        div()
                                                            .font_family(t::Face::Control.family())
                                                            .font_weight(t::Face::Control.weight())
                                                            .text_size(t::Face::Control.size())
                                                            .child(tr(self.workspace.locale, &ux.name).to_owned()),
                                                    )
                                                    .when_some(ux.unit.as_ref(), |view, unit| view.child(
                                                        div()
                                                            .font_family(t::Face::Readout.family())
                                                            .text_size(t::Face::Readout.size())
                                                            .text_color(rgb(t::BENCH_INK_DIM))
                                                            .child(format!("({unit})")),
                                                    ))
                                                    .when_some(driver, |view, edge| {
                                                        let node = self.session.localized_node_label(edge.from_node.as_str(), locale);
                                                        let port = graph.node(&edge.from_node)
                                                            .and_then(|source| source.descriptor.outputs.iter().find(|port| port.id == edge.from_port))
                                                            .map_or(edge.from_port.as_str(), |port| tr(locale, &port.name));
                                                        view.child(help().child(message(locale, "Driven by {node} · {port}", &[("node", &node), ("port", port)])))
                                                    }))
                                            .when_some(driver, |view, edge| {
                                                let source = edge.from_node.as_str().to_owned();
                                                view.child(Button::new(("jump-to-driver", index)).small().ghost()
                                                    .label(tr(locale, "Jump to source"))
                                                    .on_click(cx.listener(move |this, _, window, cx| this.jump_to_node(&source, window, cx))))
                                            })
                                            .when(driver.is_some(), |view| {
                                                let label = if editable { "Editing stored fallback" } else { "Stored fallback" };
                                                view.child(help().child(tr(locale, label)))
                                                    .child(help().child(tr(locale, "Used when this input is disconnected.")))
                                            })
                                            .when(!editable, |view| {
                                                let stored = field.draft.committed_text();
                                                let value = if boolean {
                                                    tr(locale, if stored == "true" { "On" } else { "Off" }).to_owned()
                                                } else {
                                                    ux.options.iter().find(|(value, _)| value == &stored)
                                                        .map_or(stored, |(_, label)| tr(locale, label).to_owned())
                                                };
                                                view.child(range().id(("stored-fallback", index)).test_support()
                                                    .whitespace_nowrap().overflow_hidden().text_ellipsis().child(value))
                                                    .child(Button::new(("edit-fallback", index)).small()
                                                        .label(tr(locale, "Edit fallback"))
                                                        .on_click(cx.listener(move |this, _, window, cx| {
                                                            let Some(field) = this.fields.get(index) else { return };
                                                            this.fallback_fields.insert(index);
                                                            if exact_field(field) {
                                                                window.focus(&field.state.focus_handle(cx), cx);
                                                            }
                                                            this.flow.update(cx, |_, cx| cx.notify());
                                                            cx.notify();
                                                        })))
                                            })
                                            .child(div().h_flex().flex_wrap().gap_1()
                                                .when(editable, |view| view.child(
                                                    div().capture_any_mouse_down(
                                                        cx.listener(move |this, _, window, cx| this.cancel_field(index, window, cx))
                                                    ).child(Button::new(("reset", index)).small().label(tr(locale, "Reset"))
                                                        .disabled(!field.draft.modified())
                                                        .on_click(cx.listener(move |this, _, window, cx| this.reset_field(index, window, cx))))))
                                                .child(Button::new(("port", index)).small()
                                                    .label(if field.exposed { tr(locale, "Hide input") } else { tr(locale, "As input") })
                                                    .on_click(cx.listener(move |this, _, window, cx| this.toggle_parameter_port(index, window, cx)))))
                                            .when_some(points.as_ref(),|view,points| {
                                                let selected=field.curve_index.min(points.len().saturating_sub(1));
                                                view.child(div().v_flex().gap_1()
                                                    .when_some(points.get(selected),|view,(x,y)|view.child(div()
                                                            .font_family(t::Face::Readout.family())
                                                            .text_size(t::Face::Readout.size())
                                                            .text_color(rgb(t::ROOM_INK))
                                                            .child(format!("point {} of {selected_hint}: input {x}, output {y}", selected + 1, selected_hint = points.len()))))
                                                    .child(div().h_flex().flex_wrap().gap_1()
                                                        .child(Button::new(("curve-previous",index)).label(tr(self.workspace.locale, "Previous point")).disabled(selected==0).on_click(cx.listener(move |this,_,_,cx|this.select_curve_point(index,false,cx))))
                                                        .child(Button::new(("curve-next",index)).label(tr(self.workspace.locale, "Next point")).disabled(selected+1>=points.len()).on_click(cx.listener(move |this,_,_,cx|this.select_curve_point(index,true,cx))))
                                                        .child(Button::new(("curve-add",index)).label(tr(self.workspace.locale, "Add point")).disabled(points.len()>=4096).on_click(cx.listener(move |this,_,window,cx|this.edit_curve_points(index,false,window,cx))))
                                                        .child(Button::new(("curve-remove",index)).label(tr(self.workspace.locale, "Delete point")).disabled(selected==0||selected+1>=points.len()).on_click(cx.listener(move |this,_,window,cx|this.edit_curve_points(index,true,window,cx)))))
                                                    .child(div().font_family(t::Face::Label.family()).font_weight(t::Face::Label.weight()).text_size(t::Face::Label.size()).text_color(rgb(t::ROOM_INK_DIM)).child(tr(self.workspace.locale, "Add inserts the midpoint of the widest input interval. Endpoints cannot be deleted with these controls; edit exact x,y pairs below."))))
                                            })
                                            .when(editable && (ux.point_curve || (self.selected.as_ref().is_some_and(|id| graph.node(&CoreNodeId::from(id.as_str())).is_some_and(|node| node.type_id == "core.curves")) && field.draft.descriptor.id == "gamma")), |view| view.child(self.curve_plot(index, cx)))
                                            .when_some(control, |view, control| view.child(
                                                div().id(("parameter-editor", index)).test_support().child(control)
                                            ))
                                            .when(editable && ux.multiline, |view| view.child(help().child(tr(locale, "Shift+Enter inserts a new line."))))
                                            .when_some(field.draft.allowed_bounds(false), |view, text| view.child(range().child(text)))
                                            .when_some(field.slider.as_ref().filter(|_| editable), |view, slider| {
                                                view.child(Slider::new(slider).w_full())
                                                    .when_some(field.draft.recommended_bounds(), |view, text| view.child(range().child(text)))
                                                    .when(field.draft.outside_recommended(), |view| view.child(help().child(tr(locale, "Outside recommended slider range; exact value is preserved."))))
                                            })
                                            .child(help().child(tr(locale, &ux.description).to_owned()))
                                            .when_some(field.error.as_ref().filter(|_| editable), |view, error| view.child(help().text_color(rgb(t::WAX_RED_INK)).child(error.clone())))
                                    })).into_any_element()
    }
}

fn has_image_input(node: &FlowNode) -> bool {
    node.handles.iter().any(|handle| {
        handle.handle_type == gpui_flow::HandleType::Target
            && matches!(handle.id.as_deref(), Some("image" | "scene"))
    })
}

impl Editor {
    pub(super) fn render_graph_node(
        &mut self,
        node: &FlowNode,
        zoom: f32,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ports = node
            .handles
            .iter()
            .filter_map(|handle| handle.offset)
            .fold(64.0, f32::max);
        let selected = self.selected.as_deref() == Some(node.id.as_ref());
        // Commit, then clarify: selecting one frame recedes the rest of the strip.
        let selection_focus = self.selected.is_some();
        let working = selected && zoom >= WORKING_ZOOM;
        let image_node = working && has_image_input(node);
        let has_controls = !self.fields.is_empty() || image_node;
        let editing = working && has_controls && self.controls_open;
        let focus_id = node.id.clone();
        if editing && image_node {
            self.geometry.update(cx, |helper, _| helper.zoom = zoom);
        }
        div()
            .id(SharedString::from(format!("node-content-{}", node.id)))
            .test_support()
            .w(px(300.0 * zoom))
            .v_flex()
            .gap(px(4.0 * zoom))
            .text_color(rgb(t::BENCH_INK))
            // Commit, then clarify: selecting one frame recedes the strip.
            .when(selection_focus && !selected, |view| view.opacity(0.72))
            .child(
                div()
                    .v_flex()
                    .justify_center()
                    .h(px(44.0 * zoom))
                    .gap(px(2.0 * zoom))
                    .border_b_1()
                    .border_color(rgb(t::BENCH_LINE))
                    .child(
                        div()
                            .font_family(t::Face::Title.family())
                            .font_weight(t::Face::Title.weight())
                            .text_size(t::Face::Title.size() * zoom)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(node.label.clone()),
                    )
                    .when(zoom >= WORKING_ZOOM, |header| {
                        header.child(
                            div()
                                .font_family(t::Face::EdgeCode.family())
                                .font_weight(t::Face::EdgeCode.weight())
                                .text_size(t::Face::EdgeCode.size() * zoom)
                                .text_color(rgb(t::BENCH_INK_DIM))
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(t::code(node.node_type.as_deref().unwrap_or_default())),
                        )
                    }),
            )
            .child(div().h(px((ports - 40.0) * zoom)).flex_shrink_0())
            .when(working, |view| {
                view.child(
                    div()
                        .h_flex()
                        .flex_wrap()
                        .gap_1()
                        .pt_1()
                        .border_t_1()
                        .border_color(rgb(t::BENCH_LINE))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .when(has_controls, |row| {
                            let (id, label) = if editing {
                                ("collapse-node-controls", "Collapse controls")
                            } else {
                                ("open-node-controls", "Edit controls")
                            };
                            row.child(
                                Button::new(id)
                                    .small()
                                    .label(tr(self.workspace.locale, label))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        window.focus(&this.focus, cx);
                                        this.controls_open = !editing;
                                        this.refresh_geometry(window, cx);
                                        this.flow.update(cx, |_, cx| cx.notify());
                                        cx.notify();
                                    })),
                            )
                        })
                        .child(
                            Button::new("focus-node-controls")
                                .small()
                                .ghost()
                                .label(tr(self.workspace.locale, "Focus node"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.reveal_canvas_node(&focus_id, cx)
                                })),
                        ),
                )
            })
            .when(editing, |view| {
                view.child(
                    div()
                        .id("inline-node-controls")
                        .test_support()
                        .w_full()
                        .max_h(px(
                            (self.canvas_size.1 - (ports + 110.0) * zoom).clamp(90.0, 420.0 * zoom)
                        ))
                        .overflow_y_scroll()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .child(self.parameter_references(node.id.as_ref(), cx))
                        .when(image_node, |view| view.child(self.geometry.clone()))
                        .when(!self.fields.is_empty(), |view| view.child(self.parameter_controls(cx))),
                )
            })
            // The perforated strip along the bottom edge is where a frame is
            // marked; with no state reported it stays in the mount tone.
            .child(
                div()
                    .mt(px(4.0 * zoom))
                    .h(px(5.0 * zoom))
                    .flex_shrink_0()
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                let tick = 5.0 * zoom;
                                let gap = 12.0 * zoom;
                                let mut x = bounds.origin.x;
                                while x < bounds.origin.x + bounds.size.width {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(x, bounds.origin.y),
                                            size(
                                                px(tick).min(bounds.right() - x),
                                                px(5.0 * zoom),
                                            ),
                                        ),
                                        rgb(t::BENCH_MOUNT),
                                    ));
                                    x += px(gap);
                                }
                            },
                        )
                        .size_full(),
                    ),
            )
            .into_any_element()
    }

    fn visible_geometry_node(&self, cx: &App) -> Option<&str> {
        if self.mode != WorkspaceMode::Workflow || !self.controls_open {
            return None;
        }
        let state = self.flow_state.read(cx);
        let zoom = state.viewport.zoom;
        if zoom < WORKING_ZOOM {
            return None;
        }
        let id = self.selected.as_deref()?;
        let node = state.get_node_by_id(id)?;
        let (x, y) = state.viewport.flow_to_screen(node.position);
        let width = node.measured_width.unwrap_or(px(334.0)).as_f32() * zoom;
        let height = node.measured_height.unwrap_or(px(112.0)).as_f32() * zoom;
        if x + width <= 0.0
            || y + height <= 0.0
            || x >= self.canvas_size.0
            || y >= self.canvas_size.1
            || node.hidden
            || !has_image_input(node)
        {
            return None;
        }
        Some(id)
    }

    pub(super) fn refresh_geometry_visibility(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self.visible_geometry_node(cx).is_some();
        if visible != self.geometry.read(cx).is_active() {
            self.refresh_geometry(window, cx);
        }
    }

    pub(super) fn refresh_geometry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let node = self.visible_geometry_node(cx);
        let generation = self.source_generation;
        self.geometry.update(cx, |helper, cx| {
            helper.configure(&self.session, node, generation, window, cx)
        });
    }

    fn apply_node_values(
        &mut self,
        id: &str,
        values: BTreeMap<String, ParameterValue>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let old = self.document();
        let mut candidate = self.session.editor.clone();
        for (key, value) in values {
            if let Err(error) = candidate.set_node_parameter(id, &key, value) {
                self.status = format!("Could not edit {}: {error}", self.session.node_label(id));
                cx.notify();
                return;
            }
        }
        if candidate.graph().revision() == self.session.editor.graph().revision() {
            return;
        }
        if let Ok(old) = old {
            self.remember(old);
        }
        self.session.editor = candidate;
        self.rebuild_fields(window, cx);
        self.request_preview(window, cx);
        cx.notify();
    }
}

pub(super) struct GeometryHelper {
    owner: WeakEntity<Editor>,
    driven: bool,
    key: Option<(rawweave_graph::OutputDependencyIdentity, u64)>,
    node: Option<String>,
    kind: String,
    image: Option<std::sync::Arc<RenderImage>>,
    dimensions: Option<rawweave_image::Dimensions>,
    origin: (u32, u32),
    bounds: Bounds<Pixels>,
    start: Option<Point<Pixels>>,
    end: Option<Point<Pixels>>,
    token: rawweave_rendering::CancellationToken,
    status: String,
    zoom: f32,
}
impl GeometryHelper {
    pub(super) fn new(owner: WeakEntity<Editor>) -> Self {
        Self {
            owner,
            driven: false,
            key: None,
            node: None,
            kind: String::new(),
            image: None,
            dimensions: None,
            origin: (0, 0),
            bounds: Bounds::default(),
            start: None,
            end: None,
            token: rawweave_rendering::CancellationToken::new(),
            status: "Connect an image input to use these controls".into(),
            zoom: 1.0,
        }
    }
    pub(super) fn is_active(&self) -> bool {
        self.node.is_some()
    }

    fn configure(
        &mut self,
        session: &Session,
        node: Option<&str>,
        source_generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(node) = node else {
            let was_active = self.node.take().is_some();
            if was_active {
                self.token.cancel();
                self.start = None;
                self.end = None;
            }
            let stale_source = self
                .key
                .as_ref()
                .is_some_and(|(_, generation)| *generation != source_generation);
            if stale_source || (was_active && self.image.is_none()) {
                self.key = None;
                self.dimensions = None;
                self.origin = (0, 0);
                self.status = "Connect an image input to use these controls".into();
                if let Some(image) = self.image.take() {
                    let _ = window.drop_image(image);
                }
            }
            if was_active || stale_source {
                cx.notify();
            }
            return;
        };
        let graph = session.editor.graph();
        let record = graph.node(&CoreNodeId::from(node));
        let kind = record.map_or("", |node| node.type_id.as_str());
        let driven = record.is_some_and(|node| {
            node.exposed_parameters.iter().any(|id| {
                matches!(
                    id.as_str(),
                    "x" | "y" | "width" | "height" | "start_x" | "start_y"
                        | "end_x" | "end_y" | "center_x" | "center_y" | "radius"
                )
            })
        });
        let changed_node = self.node.as_deref() != Some(node) || self.kind != kind;
        if changed_node {
            self.node = Some(node.to_owned());
            self.kind = kind.to_owned();
            self.start = None;
            self.end = None;
        }
        let changed_driven = self.driven != driven;
        self.driven = driven;
        let key = session
            .source
            .as_ref()
            .and_then(|_| session.image_input_target(node))
            .and_then(|(upstream, port)| graph.output_dependency_identity(&upstream, &port))
            .map(|dependency| (dependency, source_generation));
        if key == self.key {
            if changed_node || changed_driven {
                cx.notify();
            }
            return;
        }
        self.token.cancel();
        self.start = None;
        self.end = None;
        self.dimensions = None;
        self.origin = (0, 0);
        if let Some(image) = self.image.take() {
            let _ = window.drop_image(image);
        }
        self.key = key;
        if self.key.is_none() {
            self.status = "Connect an image input to use these controls".into();
            cx.notify();
            return;
        }
        self.status = "Reading input image…".into();
        self.token = rawweave_rendering::CancellationToken::new();
        let token = self.token.clone();
        let worker_token = token.clone();
        let snapshot = session.clone();
        let node = node.to_owned();
        let task = cx.background_executor().spawn(async move {
            snapshot.image_input_preview(&node, &worker_token)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if token.is_cancelled() {
                    return;
                }
                match result.and_then(|preview| {
                    let dims = preview.frame.full_dimensions;
                    let image =
                        crate::native_scopes::upload_raster(rawweave_rendering::scopes::Raster {
                            dimensions: preview.frame.dimensions,
                            bgra: preview.frame.bgra,
                        })?;
                    Ok((image, dims, preview.origin))
                }) {
                    Ok((image, dims, origin)) => {
                        this.image = Some(image);
                        this.dimensions = Some(dims);
                        this.origin = origin;
                        this.status = format!("Input: {} × {} px", dims.width, dims.height);
                    }
                    Err(error) => this.status = format!("Input preview unavailable: {error}"),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn local(&self, pointer: Point<Pixels>) -> Option<(f64, f64)> {
        let size = self.dimensions?;
        if self.bounds.size.width <= px(0.0) || self.bounds.size.height <= px(0.0) {
            return None;
        }
        Some((
            f64::from(
                (pointer.x - self.bounds.origin.x).as_f32() / self.bounds.size.width.as_f32(),
            ) * f64::from(size.width),
            f64::from(
                (pointer.y - self.bounds.origin.y).as_f32() / self.bounds.size.height.as_f32(),
            ) * f64::from(size.height),
        ))
    }
    fn submit(
        &mut self,
        values: BTreeMap<String, ParameterValue>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(node) = self.node.clone() else {
            return;
        };
        let owner = self.owner.clone();
        // Apply after this helper's update completes; parent refresh may update this same entity.
        window.defer(cx, move |window, cx| {
            let _ = owner.update(cx, |this, cx| {
                this.apply_node_values(&node, values, window, cx)
            });
        });
    }
    fn finish(&mut self, pointer: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let values = self
            .start
            .and_then(|start| self.local(start))
            .zip(self.local(pointer))
            .zip(self.dimensions)
            .and_then(|((start, end), size)| {
                rawweave_gpui::geometry::drawn_parameters(&self.kind, start, end, size, self.origin)
            });
        self.start = None;
        self.end = None;
        if let Some(values) = values {
            self.submit(values, window, cx);
        }
        cx.notify();
    }
    fn preset(&mut self, ratio: Option<f64>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(values) = self
            .dimensions
            .and_then(|size| rawweave_gpui::geometry::crop_preset(size, ratio))
        {
            self.submit(values, window, cx);
        }
    }
    fn resize_to(&mut self, scale: f64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(size) = self.dimensions {
            self.submit(
                [
                    (
                        "width".into(),
                        ParameterValue::Float(
                            (f64::from(size.width) * scale).round().max(1.0) as f32
                        ),
                    ),
                    (
                        "height".into(),
                        ParameterValue::Float(
                            (f64::from(size.height) * scale).round().max(1.0) as f32
                        ),
                    ),
                ]
                .into(),
                window,
                cx,
            );
        }
    }
    pub(super) fn cancel(&mut self, cx: &mut Context<Self>) {
        self.start = None;
        self.end = None;
        cx.notify();
    }
    fn driven(&self) -> bool {
        self.driven
    }
}
impl Render for GeometryHelper {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = self
            .owner
            .upgrade()
            .map(|owner| owner.read(cx).workspace.locale)
            .unwrap_or_default();
        let drawable = matches!(
            self.kind.as_str(),
            "core.crop" | "core.mask-linear-gradient" | "core.mask-radial-gradient"
        );
        let ready = self.dimensions.is_some() && !self.driven();
        let weak = cx.entity().downgrade();
        let dimensions = self.dimensions;
        let scale = dimensions.map_or(1.0, |size| {
            (300.0 * self.zoom / size.width as f32).min(180.0 * self.zoom / size.height as f32)
        });
        let thumbnail =
            dimensions.map(|size| (size.width as f32 * scale, size.height as f32 * scale));
        let start = self.start;
        let end = self.end;
        let kind = self.kind.clone();
        let overlay = canvas(
            move |bounds, _, cx| {
                let actual = dimensions.map_or(bounds, |size| {
                    let scale = (bounds.size.width.as_f32() / size.width as f32)
                        .min(bounds.size.height.as_f32() / size.height as f32);
                    let extent = gpui_kit::size(
                        px(size.width as f32 * scale),
                        px(size.height as f32 * scale),
                    );
                    Bounds::new(
                        bounds.origin
                            + point(
                                (bounds.size.width - extent.width) / 2.0,
                                (bounds.size.height - extent.height) / 2.0,
                            ),
                        extent,
                    )
                });
                let _ = weak.update(cx, |this, _| this.bounds = actual);
                actual
            },
            move |_, actual, window, _| {
                if let Some((a, b)) = start.zip(end) {
                    let clamp = |p: Point<Pixels>| {
                        point(
                            p.x.clamp(actual.left(), actual.right()),
                            p.y.clamp(actual.top(), actual.bottom()),
                        )
                    };
                    let (a, b) = (clamp(a), clamp(b));
                    let mut path = PathBuilder::stroke(px(2.0));
                    if kind == "core.crop" {
                        path.move_to(a);
                        path.line_to(point(b.x, a.y));
                        path.line_to(b);
                        path.line_to(point(a.x, b.y));
                        path.close();
                    } else if kind == "core.mask-radial-gradient" {
                        let radius = ((b.x - a.x).as_f32().hypot((b.y - a.y).as_f32())).max(1.0);
                        for i in 0..=64 {
                            let angle = i as f32 / 64.0 * std::f32::consts::TAU;
                            let p = a + point(px(angle.cos() * radius), px(angle.sin() * radius));
                            if i == 0 {
                                path.move_to(p);
                            } else {
                                path.line_to(p);
                            }
                        }
                    } else {
                        path.move_to(a);
                        path.line_to(b);
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, rgb(t::WAX_AMBER));
                    }
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        div().v_flex().gap_1().w_full().text_xs()
            .child(
                div()
                    .font_family(t::Face::Readout.family())
                    .text_size(t::Face::Readout.size())
                    .text_color(rgb(t::BENCH_INK_DIM))
                    .child(self.status.clone()),
            )
            .when(self.driven(), |view| view.child(tr(locale, "Geometry is driven by parameter ports. Hide those ports to draw or use presets.")))
            .when_some(self.image.clone(), |view,image| view.child(div().id("node-image-helper").test_support().relative().w_full().h(px(180.0*self.zoom)).overflow_hidden().bg(rgb(t::BENCH_SUNK))
                .when_some(thumbnail, |view,(width,height)| view.child(div().id("node-input-thumbnail").test_support().absolute()
                    .left(px((300.0*self.zoom-width)/2.0)).top(px((180.0*self.zoom-height)/2.0)).w(px(width)).h(px(height))
                    .child(img(image).absolute().w(px(width)).h(px(height)))))
                .child(overlay)
                .when(drawable && ready, |view| view.cursor(CursorStyle::Crosshair)
                    .on_mouse_down(MouseButton::Left,cx.listener(|this,event: &MouseDownEvent,window,cx| { cx.stop_propagation(); if let Some(owner)=this.owner.upgrade() {let focus=owner.read(cx).focus.clone(); window.focus(&focus,cx);} this.start=Some(event.position); this.end=Some(event.position); cx.notify(); }))
                    .on_mouse_move(cx.listener(|this,event: &MouseMoveEvent,_,cx| { if this.start.is_some() { this.end=Some(event.position); cx.notify(); } }))
                    .on_mouse_up(MouseButton::Left,cx.listener(|this,event: &MouseUpEvent,window,cx| this.finish(event.position,window,cx)))
                    .on_mouse_up_out(MouseButton::Left,cx.listener(|this,event: &MouseUpEvent,window,cx| this.finish(event.position,window,cx)))
                    .on_key_down(cx.listener(|this,event: &KeyDownEvent,_,cx| { if event.keystroke.key=="escape" {this.start=None;this.end=None;cx.notify();} }))
                )))
            .when(drawable, |view| view.child(if self.kind == "core.crop" { tr(locale, "Drag a crop rectangle; release to apply. Escape cancels.") } else { tr(locale, "Drag a gradient; release to apply. Escape cancels.") }))
            .when(self.kind=="core.crop", |view| view.child(div().h_flex().flex_wrap().gap_1()
                .children([("Full image",None),("Square",Some(1.0)),("3:2",Some(1.5)),("4:3",Some(4.0/3.0)),("16:9",Some(16.0/9.0))].into_iter().enumerate().map(|(i,(label,ratio))|
                    Button::new(("crop-preset",i)).small().label(tr(locale, label)).disabled(!ready || self.dimensions.and_then(|dims| rawweave_gpui::geometry::crop_preset(dims,ratio)).is_none())
                        .on_click(cx.listener(move |this,_,window,cx| this.preset(ratio,window,cx)))))))
            .when(self.kind=="core.resize", |view| view.child(div().h_flex().flex_wrap().gap_1()
                .children([("Original",1.0),("Half",0.5),("Quarter",0.25),("Three-quarter",0.75)].into_iter().enumerate().map(|(i,(label,scale))|
                    Button::new(("resize-preset",i)).small().label(tr(locale, label)).disabled(!ready).on_click(cx.listener(move |this,_,window,cx| this.resize_to(scale,window,cx)))))))
    }
}

impl Editor {
    fn curve_plot(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let locale = self.workspace.locale;
        let field = &self.fields[index];
        let scalar = field.draft.ux.scalar_curve;
        let editable = field.draft.ux.point_curve;
        let points = if editable {
            match curve_points(field.draft.text(), scalar) {
                Ok(points) => points,
                Err(error) => return div().text_xs().child(error).into_any_element(),
            }
        } else {
            let gamma = field.draft.shown_number().unwrap_or(0.0);
            if !gamma.is_finite() || gamma <= 0.0 {
                return div()
                    .child(tr(
                        locale,
                        "Enter a gamma greater than zero to show its curve.",
                    ))
                    .into_any_element();
            }
            (0..=64)
                .map(|i| {
                    let x = i as f32 / 64.0;
                    (x, x.powf(1.0 / gamma as f32))
                })
                .collect()
        };
        let mut domain = [0.0f32, 1.0, 0.0, 1.0];
        for &(x, y) in &points {
            if scalar {
                domain[0] = domain[0].min(x);
                domain[1] = domain[1].max(x);
            }
            domain[2] = domain[2].min(y);
            domain[3] = domain[3].max(y);
        }
        if let Some((active, bounds)) = self.curve_gesture
            && active == index
        {
            domain = bounds;
        }
        let chosen = field.curve_index;
        let weak = cx.entity().downgrade();
        let plot = canvas(
            move |bounds, _, cx| {
                let _ = weak.update(cx, |this, _| {
                    if let Some(field) = this.fields.get_mut(index) {
                        field.curve_bounds = Some(bounds);
                    }
                });
            },
            move |bounds, _, window, _| {
                let map = |(x, y): (f32, f32)| {
                    point(
                        bounds.left()
                            + px(curve_fraction(x, domain[0], domain[1])
                                * bounds.size.width.as_f32()),
                        bounds.bottom()
                            - px(curve_fraction(y, domain[2], domain[3])
                                * bounds.size.height.as_f32()),
                    )
                };
                let mut grid = PathBuilder::stroke(px(1.0));
                for i in 0..=4 {
                    let fraction = i as f32 / 4.0;
                    let x = bounds.left() + bounds.size.width * fraction;
                    grid.move_to(point(x, bounds.top()));
                    grid.line_to(point(x, bounds.bottom()));
                    let y = bounds.top() + bounds.size.height * fraction;
                    grid.move_to(point(bounds.left(), y));
                    grid.line_to(point(bounds.right(), y));
                }
                if let Ok(grid) = grid.build() {
                    window.paint_path(grid, rgb(t::BENCH_LINE));
                }
                let mut path = PathBuilder::stroke(px(2.0));
                for (i, &p) in points.iter().enumerate() {
                    if i == 0 {
                        path.move_to(map(p));
                    } else {
                        path.line_to(map(p));
                    }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, rgb(t::BENCH_INK));
                }
                if editable {
                    for (i, &p) in points.iter().enumerate() {
                        let radius = if i == chosen { 5.0 } else { 4.0 };
                        window.paint_quad(fill(
                            Bounds::new(
                                map(p) - point(px(radius), px(radius)),
                                size(px(radius * 2.0), px(radius * 2.0)),
                            ),
                            rgb(if i == chosen { 0xe8a33d } else { 0xf2efe6 }),
                        ));
                    }
                }
            },
        )
        .size_full();
        div()
            .v_flex()
            .gap_1()
            .w_full()
            .child(format!(
                "{} {}…{}",
                tr(locale, "Output"),
                domain[2],
                domain[3]
            ))
            .child(
                div()
                    .id(("curve-plot", index))
                    .test_support()
                    .w_full()
                    .h(px(120.0))
                    .bg(rgb(t::BENCH_SUNK))
                    .child(plot)
                    .when(editable, |view| {
                        view.cursor(CursorStyle::Crosshair)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    window.focus(&this.focus, cx);
                                    match this.curve_point_at(index, domain, event.position) {
                                        // Double-click a point to delete it.
                                        Some(hit) if event.click_count >= 2 => {
                                            this.fields[index].curve_index = hit;
                                            this.edit_curve_points(index, true, window, cx);
                                        }
                                        // Press on a point to drag it.
                                        Some(hit) => {
                                            this.fields[index].curve_index = hit;
                                            this.curve_gesture = Some((index, domain));
                                        }
                                        // Press on empty space to add a point there and keep dragging it.
                                        None => this.insert_curve_point(
                                            index,
                                            domain,
                                            event.position,
                                            window,
                                            cx,
                                        ),
                                    }
                                    cx.notify();
                                }),
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    if let Some(hit) =
                                        this.curve_point_at(index, domain, event.position)
                                    {
                                        this.fields[index].curve_index = hit;
                                        this.edit_curve_points(index, true, window, cx);
                                    }
                                }),
                            )
                            .on_mouse_move(cx.listener(
                                move |this, event: &MouseMoveEvent, window, cx| {
                                    this.drag_curve_point(index, event.position, window, cx)
                                },
                            ))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseUpEvent, window, cx| {
                                    this.drag_curve_point(index, event.position, window, cx);
                                    this.finish_curve_gesture(index, window, cx);
                                }),
                            )
                            .on_mouse_up_out(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseUpEvent, window, cx| {
                                    this.drag_curve_point(index, event.position, window, cx);
                                    this.finish_curve_gesture(index, window, cx);
                                }),
                            )
                    }),
            )
            .child(format!(
                "{} {}…{}{}",
                tr(locale, "Input"),
                domain[0],
                domain[1],
                if editable {
                    tr(
                        locale,
                        " · Click to add, drag to move, double-click or right-click to delete",
                    )
                } else {
                    ""
                }
            ))
            .into_any_element()
    }
    /// Index of the curve point drawn under `pointer`, if any.
    fn curve_point_at(
        &self,
        index: usize,
        domain: [f32; 4],
        pointer: Point<Pixels>,
    ) -> Option<usize> {
        let field = self.fields.get(index)?;
        let bounds = field.curve_bounds?;
        let points = curve_points(field.draft.text(), field.draft.ux.scalar_curve).ok()?;
        let screen = points.into_iter().map(|(x, y)| {
            (
                bounds.left().as_f32()
                    + curve_fraction(x, domain[0], domain[1]) * bounds.size.width.as_f32(),
                bounds.bottom().as_f32()
                    - curve_fraction(y, domain[2], domain[3]) * bounds.size.height.as_f32(),
            )
        });
        hit_curve_point(
            screen,
            (pointer.x.as_f32(), pointer.y.as_f32()),
            CURVE_HIT_RADIUS,
        )
    }
    /// The curve input/output under `pointer`, clamped to the plotted domain.
    fn curve_value_at(
        bounds: Bounds<Pixels>,
        domain: [f32; 4],
        pointer: Point<Pixels>,
    ) -> (f32, f32) {
        let x = (f64::from(domain[0])
            + f64::from(
                ((pointer.x - bounds.left()).as_f32() / bounds.size.width.as_f32()).clamp(0.0, 1.0),
            ) * (f64::from(domain[1]) - f64::from(domain[0]))) as f32;
        let y = (f64::from(domain[2])
            + f64::from(
                ((bounds.bottom() - pointer.y).as_f32() / bounds.size.height.as_f32())
                    .clamp(0.0, 1.0),
            ) * (f64::from(domain[3]) - f64::from(domain[2]))) as f32;
        (x, y)
    }
    fn insert_curve_point(
        &mut self,
        index: usize,
        domain: [f32; 4],
        pointer: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.fields.get_mut(index) else {
            return;
        };
        let Some(bounds) = field.curve_bounds else {
            return;
        };
        let (x, y) = Self::curve_value_at(bounds, domain, pointer);
        match insert_curve_point(field.draft.text(), field.draft.ux.scalar_curve, x, y) {
            Ok((text, selected)) => {
                field.curve_index = selected;
                field.draft.set_text(text.clone());
                field.set_widget_value(text, window, cx);
                // Committed on release, so add + drag is one undo step.
                self.curve_gesture = Some((index, domain));
            }
            Err(error) => field.error = Some(error),
        }
    }
    fn drag_curve_point(
        &mut self,
        index: usize,
        pointer: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((active, domain)) = self.curve_gesture else {
            return;
        };
        if active != index {
            return;
        }
        let Some(field) = self.fields.get_mut(index) else {
            return;
        };
        let Some(bounds) = field.curve_bounds else {
            return;
        };
        let (x, y) = Self::curve_value_at(bounds, domain, pointer);
        if let Ok(text) = rawweave_gpui::parameters::move_curve_point(
            field.draft.text(),
            field.draft.ux.scalar_curve,
            field.curve_index,
            x,
            y,
        ) {
            field.draft.set_text(text.clone());
            field.set_widget_value(text, window, cx);
            cx.notify();
        }
    }
    fn finish_curve_gesture(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .curve_gesture
            .is_some_and(|(active, _)| active == index)
        {
            self.curve_gesture = None;
            self.commit_field(index, window, cx);
            cx.notify();
        }
    }
}

impl Editor {
    fn parameter_references(&self, id: &str, _cx: &mut Context<Self>) -> AnyElement {
        let Some(node) = self.session.editor.graph().node(&CoreNodeId::from(id)) else {
            return div().into_any_element();
        };
        let mut values: BTreeMap<String, ParameterValue> = node
            .descriptor
            .parameters
            .iter()
            .map(|parameter| (parameter.id.clone(), parameter.default.clone()))
            .collect();
        values.extend(node.parameters.clone());
        let number = |key: &str, default: f32| match values.get(key) {
            Some(ParameterValue::Float(value)) => *value,
            Some(ParameterValue::Integer(value)) => *value as f32,
            None => default,
            _ => f32::NAN,
        };
        let mut view = div().v_flex().w_full().gap_1().text_xs();
        if matches!(
            node.type_id.as_str(),
            "core.levels" | "core.map-range" | "core.clamp"
        ) {
            let scene = self
                .session
                .editor
                .graph()
                .edges()
                .iter()
                .any(|edge| edge.to_node == node.id && edge.to_port == "scene");
            view = view.child(if scene {
                "Scene transfer · signed, unclipped"
            } else {
                "Parameter transfer · input to output"
            });
            view = match rawweave_gpui::parameters::transfer_points(&node.type_id, &values, scene) {
                Ok(points) => view.child(reference_diagram(points)),
                Err(error) => view.child(div().text_color(rgb(t::WAX_RED_INK)).child(error)),
            };
        } else if node.type_id == "core.mask-color-qualifier" {
            let channels = [
                number("target_r", 1.0),
                number("target_g", 1.0),
                number("target_b", 1.0),
            ];
            if node.parameters.contains_key("color") {
                view = view.child(tr(
                    self.workspace.locale,
                    "Legacy color overrides RGB; no swatch is shown.",
                ));
            } else if channels
                .iter()
                .all(|channel| channel.is_finite() && (0.0..=1.0).contains(channel))
            {
                view = view.child(
                    div()
                        .h_flex()
                        .gap_2()
                        .child(div().w(px(32.0)).h(px(24.0)).bg(Rgba {
                            r: channels[0],
                            g: channels[1],
                            b: channels[2],
                            a: 1.0,
                        }))
                        .child(format!(
                            "RGB {}, {}, {}",
                            channels[0], channels[1], channels[2]
                        )),
                );
            } else {
                view = view.child(tr(
                    self.workspace.locale,
                    "Reference requires finite RGB channels from 0 to 1.",
                ));
            }
            view = view.child(tr(
                self.workspace.locale,
                "Reference sRGB swatch only, not a working-space transform.",
            ));
        } else if node.type_id == "pro.color-zones" {
            view = view.child(hue_reference(
                self.workspace.locale,
                "Target hue",
                number("hue", 0.0),
                Some(number("width", 0.2)),
                None,
            ));
        } else if node.type_id == "pro.split-toning" {
            view = view
                .child(hue_reference(
                    self.workspace.locale,
                    "Shadow hue",
                    number("shadow_hue", 0.6),
                    None,
                    Some(number("shadow_saturation", 0.0)),
                ))
                .child(hue_reference(
                    self.workspace.locale,
                    "Highlight hue",
                    number("highlight_hue", 0.1),
                    None,
                    Some(number("highlight_saturation", 0.0)),
                ));
        } else {
            return div().into_any_element();
        }
        view.child(tr(
            self.workspace.locale,
            "Applied parameter reference; exposed inputs may override these values.",
        ))
        .into_any_element()
    }
}
/// Pointer distance (px) within which a press grabs an existing curve point.
const CURVE_HIT_RADIUS: f32 = 8.0;

fn curve_fraction(value: f32, low: f32, high: f32) -> f32 {
    ((f64::from(value) - f64::from(low)) / (f64::from(high) - f64::from(low))) as f32
}
fn reference_diagram(points: Vec<(f32, f32)>) -> AnyElement {
    let mut domain = [0.0f64, 1.0, 0.0, 1.0];
    for &(x, y) in &points {
        domain[0] = domain[0].min(f64::from(x));
        domain[1] = domain[1].max(f64::from(x));
        domain[2] = domain[2].min(f64::from(y));
        domain[3] = domain[3].max(f64::from(y));
    }
    div()
        .w_full()
        .h(px(100.0))
        .bg(rgb(t::BENCH_SUNK))
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let map = |(x, y): (f32, f32)| {
                        point(
                            bounds.left()
                                + bounds.size.width
                                    * ((f64::from(x) - domain[0]) / (domain[1] - domain[0])) as f32,
                            bounds.bottom()
                                - bounds.size.height
                                    * ((f64::from(y) - domain[2]) / (domain[3] - domain[2])) as f32,
                        )
                    };
                    let mut grid = PathBuilder::stroke(px(1.0));
                    for i in 0..=4 {
                        let fraction = i as f32 / 4.0;
                        let x = bounds.left() + bounds.size.width * fraction;
                        grid.move_to(point(x, bounds.top()));
                        grid.line_to(point(x, bounds.bottom()));
                        let y = bounds.top() + bounds.size.height * fraction;
                        grid.move_to(point(bounds.left(), y));
                        grid.line_to(point(bounds.right(), y));
                    }
                    if let Ok(path) = grid.build() {
                        window.paint_path(path, rgb(t::BENCH_LINE));
                    }
                    let mut path = PathBuilder::stroke(px(2.0));
                    for (i, &p) in points.iter().enumerate() {
                        if i == 0 {
                            path.move_to(map(p));
                        } else {
                            path.line_to(map(p));
                        }
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, rgb(t::BENCH_INK));
                    }
                },
            )
            .size_full(),
        )
        .into_any_element()
}
fn hue_reference(
    locale: rawweave_gpui::i18n::Locale,
    label: &str,
    hue: f32,
    radius: Option<f32>,
    saturation: Option<f32>,
) -> AnyElement {
    if !hue.is_finite()
        || !(0.0..=1.0).contains(&hue)
        || radius.is_some_and(|radius| !radius.is_finite() || !(0.001..=0.5).contains(&radius))
        || saturation
            .is_some_and(|saturation| !saturation.is_finite() || !(0.0..=1.0).contains(&saturation))
    {
        return div()
            .child(tr(
                locale,
                "Enter finite hue (0–360°), radius (0.36–180°), and saturation (0–100%).",
            ))
            .into_any_element();
    }
    div()
        .v_flex()
        .gap_1()
        .w_full()
        .child(format!(
            "{}: {:.1}°{}",
            tr(locale, label),
            hue * 360.0,
            radius
                .map(|radius| format!(" · radius {:.1}°", radius * 360.0))
                .or_else(|| saturation
                    .map(|saturation| format!(" · saturation {:.1}%", saturation * 100.0)))
                .unwrap_or_default()
        ))
        .child(
            div().w_full().h(px(24.0)).child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        for i in 0..72 {
                            let left = bounds.left() + bounds.size.width * (i as f32 / 72.0);
                            let right = bounds.left() + bounds.size.width * ((i + 1) as f32 / 72.0);
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(left, bounds.top()),
                                    size(right - left, px(14.0)),
                                ),
                                hsla(i as f32 / 72.0, 1.0, 0.5, 1.0),
                            ));
                            let center = (i as f32 + 0.5) / 72.0;
                            let distance = (center - hue % 1.0).abs();
                            let distance = distance.min(1.0 - distance);
                            if radius.is_some_and(|radius| distance <= radius) {
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(left, bounds.top() + px(18.0)),
                                        size(right - left, px(4.0)),
                                    ),
                                    rgb(t::BENCH_INK),
                                ));
                            }
                        }
                        let marker = bounds.left() + bounds.size.width * (hue % 1.0);
                        window.paint_quad(fill(
                            Bounds::new(
                                point(marker - px(1.0), bounds.top()),
                                size(px(2.0), px(16.0)),
                            ),
                            rgb(t::BENCH_SUNK),
                        ));
                    },
                )
                .size_full(),
            ),
        )
        .child(tr(
            locale,
            "0° · 180° · 360° · saturated hue reference, not a color-managed result.",
        ))
        .into_any_element()
}
