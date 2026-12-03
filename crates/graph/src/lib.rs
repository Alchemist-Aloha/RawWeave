use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use rawweave_core::{CoreError, NodeId};
use rawweave_node_api::{
    EvaluationContext, ExecutionCapability, Inputs, LazyCondition, LazyInputGate, NodeDescriptor,
    NodeError, NodeImplementationIdentity, NodeRegistry, NodeResult, ParameterType, ParameterValue,
    Value,
};
use rawweave_rendering::{
    CacheKey, CancellationToken, CollectionError, CollectionScheduler, GraphRevision,
    MaskRenderResult, MemberCacheKey, MemberWork, MemoryRenderCache, RenderResult, TileCoord,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

mod checkpoint;
mod workflow;

pub use checkpoint::*;
pub use rawweave_node_api::EvaluationPolicy;
pub use workflow::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: NodeId,
    pub type_id: String,
    pub descriptor: NodeDescriptor,
    pub parameters: rawweave_node_api::Parameters,
    /// Parameters optionally exposed as typed input ports. Exposed parameters
    /// may be connected without becoming static descriptor inputs.
    #[serde(default)]
    pub exposed_parameters: BTreeSet<String>,
}

/// The wildcard type id accepted by generic routing nodes such as `Switch`.
pub const ANY_TYPE: &str = "core.Any";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphEdge {
    pub from_node: NodeId,
    pub from_port: String,
    pub to_node: NodeId,
    pub to_port: String,
}

/// The exact authored dependency cone of one output. Unlike a graph revision
/// (or a hash), equality remains meaningful across undo, load and graph forks.
#[derive(PartialEq)]
pub struct OutputDependencyIdentity {
    target: (NodeId, String),
    nodes: BTreeMap<NodeId, OutputDependencyNode>,
    artifact_store: Option<ArtifactStore>,
}

struct OutputDependencyNode {
    node: GraphNode,
    implementation: Option<NodeImplementationIdentity>,
    inputs: Vec<GraphEdge>,
    checkpoint: Option<(u32, Option<ArtifactId>)>,
}

impl PartialEq for OutputDependencyNode {
    fn eq(&self, other: &Self) -> bool {
        self.implementation == other.implementation
            && self.inputs == other.inputs
            && self.checkpoint == other.checkpoint
            && self.node == other.node
            && self.node.parameters.values().zip(other.node.parameters.values()).all(
                |(a, b)| match (a, b) {
                    (ParameterValue::Float(a), ParameterValue::Float(b)) => {
                        a.to_bits() == b.to_bits()
                    }
                    _ => true,
                },
            )
    }
}

#[derive(Debug, Error)]
pub enum GraphError {
    #[error("node '{0}' already exists")]
    DuplicateNode(NodeId),
    #[error("node '{0}' does not exist")]
    MissingNode(NodeId),
    #[error("node type '{type_id}' is not registered")]
    UnknownNodeType { type_id: String },
    #[error("port '{port}' does not exist on node '{node}'")]
    MissingPort { node: NodeId, port: String },
    #[error("cannot connect '{actual}' to '{expected}'")]
    TypeMismatch { expected: String, actual: String },
    #[error("input '{node}:{port}' already has a connection")]
    InputAlreadyConnected { node: NodeId, port: String },
    #[error("connection does not exist")]
    EdgeNotFound,
    #[error("connection would create a cycle")]
    CycleDetected,
    #[error("parameter '{parameter}' does not exist on node '{node}'")]
    MissingParameter { node: NodeId, parameter: String },
    #[error("parameter '{parameter}' on node '{node}' has the wrong type")]
    ParameterTypeMismatch { node: NodeId, parameter: String },
    #[error("parameter '{parameter}' on node '{node}' is outside its allowed range")]
    ParameterOutOfRange { node: NodeId, parameter: String },
    #[error("parameter '{parameter}' on node '{node}' must be finite")]
    ParameterNotFinite { node: NodeId, parameter: String },
    #[error("output '{node}:{port}' was not produced")]
    MissingOutput { node: NodeId, port: String },
    #[error("node '{node}' failed: {source}")]
    Evaluation { node: NodeId, source: NodeError },
    #[error("collection evaluation failed: {0}")]
    Collection(#[from] CollectionError),
    #[error("invalid node id: {0}")]
    InvalidNodeId(#[from] CoreError),
    #[error("workflow serialization failed: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("checkpoint evaluation failed: {0}")]
    Checkpoint(#[from] CheckpointError),
}

#[derive(Clone, Debug)]
pub struct Graph {
    nodes: BTreeMap<NodeId, GraphNode>,
    edges: Vec<GraphEdge>,
    revision: u64,
    registry: NodeRegistry,
    render_cache: Arc<Mutex<MemoryRenderCache>>,
    collection_scheduler: CollectionScheduler,
    checkpoints: Arc<Mutex<BTreeMap<NodeId, Checkpoint>>>,
    artifact_store: ArtifactStore,
}

#[derive(Serialize, Deserialize)]
struct GraphDocument {
    nodes: BTreeMap<NodeId, GraphNode>,
    edges: Vec<GraphEdge>,
    revision: u64,
    #[serde(default)]
    checkpoints: BTreeMap<NodeId, Checkpoint>,
}

#[derive(Serialize)]
struct GraphDependencyDocument<'a> {
    nodes: &'a BTreeMap<NodeId, GraphNode>,
    edges: &'a [GraphEdge],
}

impl Serialize for Graph {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let checkpoints = self
            .checkpoints
            .lock()
            .map_err(|_| serde::ser::Error::custom("checkpoint store is poisoned"))?
            .clone();
        GraphDocument {
            nodes: self.nodes.clone(),
            edges: self.edges.clone(),
            revision: self.revision,
            checkpoints,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Graph {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let document = GraphDocument::deserialize(deserializer)?;
        Ok(Self {
            nodes: document.nodes,
            edges: document.edges,
            revision: document.revision,
            registry: NodeRegistry::default(),
            render_cache: Arc::new(Mutex::new(MemoryRenderCache::default())),
            collection_scheduler: CollectionScheduler::default(),
            checkpoints: Arc::new(Mutex::new(document.checkpoints)),
            artifact_store: ArtifactStore::memory(),
        })
    }
}

#[derive(Clone)]
struct EvaluatedNode {
    result: NodeResult,
    output_hash: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum BackendIdentity {
    NoRenderContext,
    Cpu,
    Gpu(u64),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct MemoKey {
    node_id: NodeId,
    requested_output: Option<String>,
    requested_region: Option<rawweave_image::Region>,
    tile: TileCoord,
    mip_level: u8,
    source_image_mip: u8,
    quality: rawweave_rendering::PreviewQuality,
    backend: BackendIdentity,
}

struct EvaluationState<'a> {
    cancellation: &'a CancellationToken,
    memo: HashMap<MemoKey, EvaluatedNode>,
    visiting: BTreeSet<NodeId>,
}

impl<'a> EvaluationState<'a> {
    fn new(cancellation: &'a CancellationToken) -> Self {
        Self {
            cancellation,
            memo: HashMap::new(),
            visiting: BTreeSet::new(),
        }
    }

    fn check_cancelled(&self) -> Result<(), GraphError> {
        if self.cancellation.is_cancelled() {
            return Err(CollectionError::Cancelled {
                completed: 0,
                total: 0,
            }
            .into());
        }
        Ok(())
    }
}

impl Graph {
    pub fn new(registry: NodeRegistry) -> Self {
        Self {
            nodes: BTreeMap::new(),
            edges: Vec::new(),
            revision: 0,
            registry,
            render_cache: Arc::new(Mutex::new(MemoryRenderCache::default())),
            collection_scheduler: CollectionScheduler::default(),
            checkpoints: Arc::new(Mutex::new(BTreeMap::new())),
            artifact_store: ArtifactStore::memory(),
        }
    }

    pub fn with_render_cache(mut self, cache: MemoryRenderCache) -> Self {
        self.render_cache = Arc::new(Mutex::new(cache));
        self
    }

    /// Configure bounded parallel work used by graph-owned ImageSet map nodes.
    pub fn with_collection_scheduler(mut self, scheduler: CollectionScheduler) -> Self {
        self.collection_scheduler = scheduler;
        self
    }

    /// Configure the maximum number of ImageSet members evaluated at once.
    pub fn with_collection_concurrency(self, concurrency: usize) -> Self {
        self.with_collection_scheduler(CollectionScheduler::new(concurrency))
    }

    pub fn collection_scheduler(&self) -> &CollectionScheduler {
        &self.collection_scheduler
    }

    /// Attach the durable store used by checkpoints during normal graph
    /// evaluation. The store is shared by graph clones.
    pub fn with_artifact_store(mut self, store: ArtifactStore) -> Self {
        self.artifact_store = store;
        self
    }

    pub fn artifact_store(&self) -> ArtifactStore {
        self.artifact_store.clone()
    }

    /// Register the committed state for a manual checkpoint node. Normal
    /// demand-driven evaluation uses this state instead of instantiating a
    /// `ManualCheckpoint` node.
    pub fn register_checkpoint(&mut self, checkpoint: Checkpoint) -> Result<(), GraphError> {
        let node_id =
            NodeId::try_new(checkpoint.node_id.as_str()).map_err(GraphError::InvalidNodeId)?;
        let node = self
            .nodes
            .get(&node_id)
            .ok_or_else(|| GraphError::MissingNode(node_id.clone()))?;
        if node.descriptor.evaluation_policy != EvaluationPolicy::ManualCheckpoint {
            return Err(GraphError::Evaluation {
                node: node_id,
                source: NodeError::Message("node is not a manual checkpoint".to_owned()),
            });
        }
        if checkpoint.node_version != node.descriptor.version {
            return Err(GraphError::Checkpoint(
                CheckpointError::NodeVersionMismatch {
                    expected: node.descriptor.version,
                    actual: checkpoint.node_version,
                },
            ));
        }
        let affected = self.downstream_nodes(&node.id);
        let mut checkpoints = self
            .checkpoints
            .lock()
            .map_err(|_| GraphError::Checkpoint(CheckpointError::StorePoisoned))?;
        if checkpoints.get(&node_id) == Some(&checkpoint) {
            return Ok(());
        }
        checkpoints.insert(node_id, checkpoint);
        drop(checkpoints);
        self.invalidate_nodes(&affected);
        self.bump_revision();
        Ok(())
    }

    pub fn set_checkpoint(&mut self, checkpoint: Checkpoint) -> Result<(), GraphError> {
        self.register_checkpoint(checkpoint)
    }

    pub fn checkpoint(&self, node_id: &NodeId) -> Result<Option<Checkpoint>, GraphError> {
        Ok(self
            .checkpoints
            .lock()
            .map_err(|_| GraphError::Checkpoint(CheckpointError::StorePoisoned))?
            .get(node_id)
            .cloned())
    }

    pub fn commit_checkpoint(
        &self,
        node_id: &NodeId,
        artifact: CheckpointArtifact,
    ) -> Result<(), GraphError> {
        let mut checkpoints = self
            .checkpoints
            .lock()
            .map_err(|_| GraphError::Checkpoint(CheckpointError::StorePoisoned))?;
        let checkpoint = checkpoints
            .get_mut(node_id)
            .ok_or_else(|| GraphError::MissingNode(node_id.clone()))?;
        checkpoint.commit(artifact, &self.artifact_store)?;
        Ok(())
    }

    pub fn render_cache(&self) -> Arc<Mutex<MemoryRenderCache>> {
        Arc::clone(&self.render_cache)
    }

    pub fn graph_revision(&self) -> GraphRevision {
        GraphRevision::from(self.revision)
    }

    pub fn with_registry(mut self, registry: NodeRegistry) -> Self {
        self.registry = registry;
        self
    }

    pub fn registry(&self) -> NodeRegistry {
        self.registry.clone()
    }

    pub fn nodes(&self) -> &BTreeMap<NodeId, GraphNode> {
        &self.nodes
    }

    pub fn node(&self, id: &NodeId) -> Option<&GraphNode> {
        self.nodes.get(id)
    }

    pub fn output_dependency_identity(
        &self,
        target: &str,
        port: &str,
    ) -> Option<OutputDependencyIdentity> {
        let target = NodeId::from(target);
        self.nodes.get(&target)?.descriptor.output(port)?;
        let mut pending = vec![&target];
        let mut incoming: HashMap<&NodeId, Vec<&GraphEdge>> = HashMap::new();
        for edge in &self.edges {
            incoming.entry(&edge.to_node).or_default().push(edge);
        }
        let mut nodes = BTreeMap::new();
        let mut artifact_store = None;
        while let Some(id) = pending.pop() {
            if nodes.contains_key(id) {
                continue;
            }
            let node = self.nodes.get(id)?;
            let mut inputs: Vec<_> = incoming
                .remove(id)
                .unwrap_or_default()
                .into_iter()
                .map(|edge| {
                    pending.push(&edge.from_node);
                    edge.clone()
                })
                .collect();
            inputs.sort_unstable_by(|a, b| a.to_port.cmp(&b.to_port));
            let checkpoint = if node.descriptor.evaluation_policy == EvaluationPolicy::ManualCheckpoint {
                self.checkpoints.lock().ok()?.get(id).map(|checkpoint| {
                    let artifact = checkpoint.committed_artifact_id().cloned();
                    if artifact.is_some() && artifact_store.is_none() {
                        artifact_store = Some(self.artifact_store.clone());
                    }
                    (checkpoint.node_version, artifact)
                })
            } else {
                None
            };
            let mut authored = node.clone();
            // Lazy gating may omit an input at runtime. Only prune a literal if
            // the normal evaluator always overwrites it with the wired value.
            if node.descriptor.lazy_inputs.is_empty()
                && node.descriptor.evaluation_policy == EvaluationPolicy::Automatic
            {
                authored.exposed_parameters.retain(|parameter| {
                    node.descriptor.input(parameter).is_none()
                        && inputs.iter().any(|edge| edge.to_port.as_str() == parameter.as_str())
                });
                for parameter in &authored.exposed_parameters {
                    authored.parameters.remove(parameter);
                }
            }
            nodes.insert(
                id.clone(),
                OutputDependencyNode {
                    node: authored,
                    implementation: self.registry.implementation_identity(&node.type_id),
                    inputs,
                    checkpoint,
                },
            );
        }
        Some(OutputDependencyIdentity {
            target: (target, port.to_owned()),
            nodes,
            artifact_store,
        })
    }

    /// Conservative opt-in: geometry, masks, collections and unknown/custom
    /// operations must keep the full-size source and their original coordinates.
    pub fn supports_source_mip(&self, target: &str) -> bool {
        let mut pending = vec![NodeId::from(target)];
        let mut visited = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !visited.insert(id.clone()) {
                continue;
            }
            let Some(node) = self.nodes.get(&id) else {
                return false;
            };
            if node.descriptor.evaluation_policy != EvaluationPolicy::Automatic
                || !node.descriptor.supports(ExecutionCapability::PointwisePreview)
            {
                return false;
            }
            pending.extend(
                self.edges
                    .iter()
                    .filter(|edge| edge.to_node == id)
                    .map(|edge| edge.from_node.clone()),
            );
        }
        true
    }

    pub fn edges(&self) -> &[GraphEdge] {
        &self.edges
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn clone_selection(&self, selection: &BTreeSet<NodeId>) -> Result<Self, GraphError> {
        for node_id in selection {
            if !self.nodes.contains_key(node_id) {
                return Err(GraphError::MissingNode(node_id.clone()));
            }
        }
        let nodes = self
            .nodes
            .iter()
            .filter(|(node_id, _)| selection.contains(*node_id))
            .map(|(node_id, node)| (node_id.clone(), node.clone()))
            .collect();
        let edges = self
            .edges
            .iter()
            .filter(|edge| selection.contains(&edge.from_node) && selection.contains(&edge.to_node))
            .cloned()
            .collect();
        Ok(Self {
            nodes,
            edges,
            revision: 0,
            registry: self.registry.clone(),
            render_cache: Arc::new(Mutex::new(MemoryRenderCache::default())),
            collection_scheduler: self.collection_scheduler.clone(),
            checkpoints: Arc::new(Mutex::new(BTreeMap::new())),
            artifact_store: self.artifact_store.clone(),
        })
    }

    pub fn downstream_nodes(&self, source: &NodeId) -> BTreeSet<NodeId> {
        let mut downstream = BTreeSet::new();
        let mut pending = vec![source.clone()];
        while let Some(node) = pending.pop() {
            if !downstream.insert(node.clone()) {
                continue;
            }
            pending.extend(
                self.edges
                    .iter()
                    .filter(|edge| edge.from_node == node)
                    .map(|edge| edge.to_node.clone()),
            );
        }
        downstream
    }

    pub fn add_node(&mut self, id: NodeId, type_id: &str) -> Result<(), GraphError> {
        NodeId::try_new(id.as_str()).map_err(GraphError::InvalidNodeId)?;
        if self.nodes.contains_key(&id) {
            return Err(GraphError::DuplicateNode(id));
        }
        let descriptor = self.registry.descriptor(type_id).cloned().ok_or_else(|| {
            GraphError::UnknownNodeType {
                type_id: type_id.to_owned(),
            }
        })?;
        let node = GraphNode {
            id: id.clone(),
            type_id: type_id.to_owned(),
            parameters: descriptor.parameter_defaults(),
            descriptor,
            exposed_parameters: BTreeSet::new(),
        };
        self.nodes.insert(id, node);
        self.bump_revision();
        Ok(())
    }

    /// Expose a node parameter as a typed input port so it may be driven by a
    /// connection. The stored literal value is preserved.
    pub fn expose_parameter(
        &mut self,
        node_id: &NodeId,
        parameter_id: &str,
    ) -> Result<(), GraphError> {
        let node = self
            .nodes
            .get_mut(node_id)
            .ok_or_else(|| GraphError::MissingNode(node_id.clone()))?;
        if node.descriptor.parameter(parameter_id).is_none() {
            return Err(GraphError::MissingParameter {
                node: node_id.clone(),
                parameter: parameter_id.to_owned(),
            });
        }
        node.exposed_parameters.insert(parameter_id.to_owned());
        self.bump_revision();
        Ok(())
    }

    /// Stop exposing a parameter. Any connection targeting it is removed and
    /// the stored literal value becomes authoritative again.
    pub fn unexpose_parameter(
        &mut self,
        node_id: &NodeId,
        parameter_id: &str,
    ) -> Result<(), GraphError> {
        let node = self
            .nodes
            .get_mut(node_id)
            .ok_or_else(|| GraphError::MissingNode(node_id.clone()))?;
        if node.descriptor.parameter(parameter_id).is_none() {
            return Err(GraphError::MissingParameter {
                node: node_id.clone(),
                parameter: parameter_id.to_owned(),
            });
        }
        let was_exposed = node.exposed_parameters.remove(parameter_id);
        let dropped = self
            .edges
            .iter()
            .any(|edge| edge.to_node == *node_id && edge.to_port == parameter_id);
        self.edges
            .retain(|edge| !(edge.to_node == *node_id && edge.to_port == parameter_id));
        if was_exposed || dropped {
            let affected = self.downstream_nodes(node_id);
            self.invalidate_nodes(&affected);
            self.bump_revision();
        }
        Ok(())
    }

    pub fn remove_node(&mut self, id: &NodeId) -> Result<(), GraphError> {
        let affected = self.downstream_nodes(id);
        if self.nodes.remove(id).is_none() {
            return Err(GraphError::MissingNode(id.clone()));
        }
        self.edges
            .retain(|edge| &edge.from_node != id && &edge.to_node != id);
        self.invalidate_nodes(&affected);
        self.bump_revision();
        Ok(())
    }

    pub fn set_parameter(
        &mut self,
        node_id: &NodeId,
        parameter_id: &str,
        value: ParameterValue,
    ) -> Result<(), GraphError> {
        {
            let node = self
                .nodes
                .get_mut(node_id)
                .ok_or_else(|| GraphError::MissingNode(node_id.clone()))?;
            let descriptor = node.descriptor.parameter(parameter_id).ok_or_else(|| {
                GraphError::MissingParameter {
                    node: node_id.clone(),
                    parameter: parameter_id.to_owned(),
                }
            })?;
            if descriptor.parameter_type != value.parameter_type() {
                return Err(GraphError::ParameterTypeMismatch {
                    node: node_id.clone(),
                    parameter: parameter_id.to_owned(),
                });
            }
            if let ParameterValue::Float(number) = &value {
                if !number.is_finite() {
                    return Err(GraphError::ParameterNotFinite {
                        node: node_id.clone(),
                        parameter: parameter_id.to_owned(),
                    });
                }
                if descriptor.min.is_some_and(|minimum| *number < minimum)
                    || descriptor.max.is_some_and(|maximum| *number > maximum)
                {
                    return Err(GraphError::ParameterOutOfRange {
                        node: node_id.clone(),
                        parameter: parameter_id.to_owned(),
                    });
                }
                node.parameters.insert(parameter_id.to_owned(), value);
            } else {
                node.parameters.insert(parameter_id.to_owned(), value);
            }
        }
        let affected = self.downstream_nodes(node_id);
        self.invalidate_nodes(&affected);
        self.bump_revision();
        Ok(())
    }

    pub fn connect(
        &mut self,
        from_node: NodeId,
        from_port: &str,
        to_node: NodeId,
        to_port: &str,
    ) -> Result<(), GraphError> {
        let source = self
            .nodes
            .get(&from_node)
            .ok_or_else(|| GraphError::MissingNode(from_node.clone()))?;
        let source_type = source
            .descriptor
            .output(from_port)
            .ok_or_else(|| GraphError::MissingPort {
                node: from_node.clone(),
                port: from_port.to_owned(),
            })?
            .data_type
            .clone();
        let target = self
            .nodes
            .get(&to_node)
            .ok_or_else(|| GraphError::MissingNode(to_node.clone()))?;
        let expected_type =
            target_input_type(target, to_port).ok_or_else(|| GraphError::MissingPort {
                node: to_node.clone(),
                port: to_port.to_owned(),
            })?;
        if !types_compatible(&expected_type, &source_type) {
            return Err(GraphError::TypeMismatch {
                expected: expected_type,
                actual: source_type,
            });
        }
        if self
            .edges
            .iter()
            .any(|edge| edge.to_node == to_node && edge.to_port == to_port)
        {
            return Err(GraphError::InputAlreadyConnected {
                node: to_node,
                port: to_port.to_owned(),
            });
        }

        self.edges.push(GraphEdge {
            from_node,
            from_port: from_port.to_owned(),
            to_node: to_node.clone(),
            to_port: to_port.to_owned(),
        });
        if self.has_cycle() {
            self.edges.pop();
            return Err(GraphError::CycleDetected);
        }
        let affected = self.downstream_nodes(&to_node);
        self.invalidate_nodes(&affected);
        self.bump_revision();
        Ok(())
    }

    pub fn disconnect(
        &mut self,
        from_node: NodeId,
        from_port: &str,
        to_node: NodeId,
        to_port: &str,
    ) -> Result<(), GraphError> {
        let index = self
            .edges
            .iter()
            .position(|edge| {
                edge.from_node == from_node
                    && edge.from_port == from_port
                    && edge.to_node == to_node
                    && edge.to_port == to_port
            })
            .ok_or(GraphError::EdgeNotFound)?;
        let affected = self.downstream_nodes(&to_node);
        self.edges.remove(index);
        self.invalidate_nodes(&affected);
        self.bump_revision();
        Ok(())
    }

    pub fn validate(&self) -> Result<(), GraphError> {
        let mut connected_inputs = BTreeSet::new();
        for edge in &self.edges {
            if !connected_inputs.insert((&edge.to_node, edge.to_port.as_str())) {
                return Err(GraphError::InputAlreadyConnected {
                    node: edge.to_node.clone(),
                    port: edge.to_port.clone(),
                });
            }
            let source = self
                .nodes
                .get(&edge.from_node)
                .ok_or_else(|| GraphError::MissingNode(edge.from_node.clone()))?;
            let target = self
                .nodes
                .get(&edge.to_node)
                .ok_or_else(|| GraphError::MissingNode(edge.to_node.clone()))?;
            let source_port = source.descriptor.output(&edge.from_port).ok_or_else(|| {
                GraphError::MissingPort {
                    node: edge.from_node.clone(),
                    port: edge.from_port.clone(),
                }
            })?;
            let expected_type = target_input_type(target, &edge.to_port).ok_or_else(|| {
                GraphError::MissingPort {
                    node: edge.to_node.clone(),
                    port: edge.to_port.clone(),
                }
            })?;
            if !types_compatible(&expected_type, &source_port.data_type) {
                return Err(GraphError::TypeMismatch {
                    expected: expected_type,
                    actual: source_port.data_type.clone(),
                });
            }
        }
        if self.has_cycle() {
            return Err(GraphError::CycleDetected);
        }
        Ok(())
    }

    /// Validate graph topology and the portions of its edges whose node types
    /// are available. This is used while importing workflows that may refer to
    /// an optional node pack; execution still requires full validation.
    pub(crate) fn validate_for_import(&self) -> Result<(), GraphError> {
        let mut connected_inputs = BTreeSet::new();
        for edge in &self.edges {
            if !connected_inputs.insert((&edge.to_node, edge.to_port.as_str())) {
                return Err(GraphError::InputAlreadyConnected {
                    node: edge.to_node.clone(),
                    port: edge.to_port.clone(),
                });
            }
            let source = self
                .nodes
                .get(&edge.from_node)
                .ok_or_else(|| GraphError::MissingNode(edge.from_node.clone()))?;
            let target = self
                .nodes
                .get(&edge.to_node)
                .ok_or_else(|| GraphError::MissingNode(edge.to_node.clone()))?;
            let source_available = self.registry.descriptor(&source.type_id).is_some();
            let target_available = self.registry.descriptor(&target.type_id).is_some();

            let source_port = if source_available {
                Some(source.descriptor.output(&edge.from_port).ok_or_else(|| {
                    GraphError::MissingPort {
                        node: edge.from_node.clone(),
                        port: edge.from_port.clone(),
                    }
                })?)
            } else {
                None
            };
            let expected_type = if target_available {
                Some(target_input_type(target, &edge.to_port).ok_or_else(|| {
                    GraphError::MissingPort {
                        node: edge.to_node.clone(),
                        port: edge.to_port.clone(),
                    }
                })?)
            } else {
                None
            };
            if let (Some(source_port), Some(expected_type)) = (source_port, expected_type)
                && !types_compatible(&expected_type, &source_port.data_type)
            {
                return Err(GraphError::TypeMismatch {
                    expected: expected_type,
                    actual: source_port.data_type.clone(),
                });
            }
        }
        if self.has_cycle() {
            return Err(GraphError::CycleDetected);
        }
        Ok(())
    }

    pub fn evaluate(
        &self,
        node_id: &NodeId,
        output_port: &str,
        context: &EvaluationContext,
    ) -> Result<Value, GraphError> {
        match context.cancellation.as_ref() {
            Some(cancellation) => self.evaluate_with_cancellation(node_id, output_port, context, cancellation),
            None => self.evaluate_with_cancellation(node_id, output_port, context, &CancellationToken::new()),
        }
    }

    /// Evaluate with one cooperative cancellation token across all reachable
    /// nodes and collection members.
    pub fn evaluate_with_cancellation(
        &self,
        node_id: &NodeId,
        output_port: &str,
        context: &EvaluationContext,
        cancellation: &CancellationToken,
    ) -> Result<Value, GraphError> {
        let node = self
            .nodes
            .get(node_id)
            .ok_or_else(|| GraphError::MissingNode(node_id.clone()))?;
        if node.descriptor.output(output_port).is_none() {
            return Err(GraphError::MissingPort {
                node: node_id.clone(),
                port: output_port.to_owned(),
            });
        }
        let mut state = EvaluationState::new(cancellation);
        let result = self.evaluate_node(node_id, Some(output_port), context, None, &mut state)?;
        state.check_cancelled()?;
        result
            .result
            .outputs
            .get(output_port)
            .cloned()
            .ok_or_else(|| GraphError::MissingOutput {
                node: node_id.clone(),
                port: output_port.to_owned(),
            })
    }

    /// Resolve a manual checkpoint without executing its node instance.
    ///
    /// The dependency hash is refreshed from the evaluated upstream outputs;
    /// stale checkpoints continue to serve their last committed artifact so
    /// downstream automatic nodes remain usable until an explicit regenerate.
    pub fn evaluate_checkpoint(
        &self,
        node_id: &NodeId,
        output_port: &str,
        context: &EvaluationContext,
        checkpoint: &mut Checkpoint,
        store: &ArtifactStore,
    ) -> Result<Value, GraphError> {
        let node = self
            .nodes
            .get(node_id)
            .ok_or_else(|| GraphError::MissingNode(node_id.clone()))?;
        if node.descriptor.evaluation_policy != EvaluationPolicy::ManualCheckpoint {
            return Err(GraphError::Evaluation {
                node: node_id.clone(),
                source: NodeError::Message("node is not a manual checkpoint".to_owned()),
            });
        }
        let output =
            node.descriptor
                .output(output_port)
                .ok_or_else(|| GraphError::MissingPort {
                    node: node_id.clone(),
                    port: output_port.to_owned(),
                })?;
        if checkpoint.node_id != node_id.as_str() {
            return Err(GraphError::Checkpoint(CheckpointError::InvalidProvenance(
                "checkpoint belongs to a different node".to_owned(),
            )));
        }
        if checkpoint.node_version != node.descriptor.version {
            return Err(GraphError::Checkpoint(
                CheckpointError::NodeVersionMismatch {
                    expected: node.descriptor.version,
                    actual: checkpoint.node_version,
                },
            ));
        }

        let mut upstream_values = BTreeMap::new();
        for edge in self.edges.iter().filter(|edge| edge.to_node == *node_id) {
            let value = self.evaluate(&edge.from_node, &edge.from_port, context)?;
            upstream_values.insert(
                format!("{}:{}->{}", edge.from_node, edge.from_port, edge.to_port),
                value,
            );
        }
        let mut parameters = node.parameters.clone();
        for parameter in &node.descriptor.parameters {
            if let Some(over) = context.parameter_override(node_id.as_str(), &parameter.id)
                && over.parameter_type() == parameter.parameter_type
            {
                parameters.insert(parameter.id.clone(), over.clone());
            }
        }
        checkpoint.set_dependency_hash(manual_dependency_hash(
            node,
            output_port,
            &parameters,
            &upstream_values,
            context,
        ));
        let artifact = checkpoint
            .committed_artifact(store)?
            .ok_or(CheckpointError::NoCommittedArtifact)?;
        let value = artifact.payload.to_value();
        if !types_compatible(&output.data_type, value.data_type()) {
            return Err(GraphError::TypeMismatch {
                expected: output.data_type.clone(),
                actual: value.data_type().to_owned(),
            });
        }
        Ok(value)
    }

    /// Execute a manual checkpoint node for an explicit generation attempt.
    ///
    /// Normal graph evaluation never executes `ManualCheckpoint` nodes; it
    /// resolves their committed artifact instead. Generation is the one
    /// deliberate exception and bypasses the barrier only for the requested
    /// node. Any upstream manual checkpoints still resolve their committed
    /// artifacts, so generation cannot accidentally turn the whole graph into
    /// an automatic evaluation.
    pub fn evaluate_checkpoint_generation(
        &self,
        node_id: &NodeId,
        output_port: &str,
        context: &EvaluationContext,
    ) -> Result<Value, GraphError> {
        let node = self
            .nodes
            .get(node_id)
            .ok_or_else(|| GraphError::MissingNode(node_id.clone()))?;
        if node.descriptor.evaluation_policy != EvaluationPolicy::ManualCheckpoint {
            return Err(GraphError::Evaluation {
                node: node_id.clone(),
                source: NodeError::Message("node is not a manual checkpoint".to_owned()),
            });
        }
        if node.descriptor.output(output_port).is_none() {
            return Err(GraphError::MissingPort {
                node: node_id.clone(),
                port: output_port.to_owned(),
            });
        }
        let cancellation = CancellationToken::new();
        let mut state = EvaluationState::new(&cancellation);
        let result = self.evaluate_node(
            node_id,
            Some(output_port),
            context,
            Some(node_id),
            &mut state,
        )?;
        result
            .result
            .outputs
            .get(output_port)
            .cloned()
            .ok_or_else(|| GraphError::MissingOutput {
                node: node_id.clone(),
                port: output_port.to_owned(),
            })
    }

    pub fn to_json(&self) -> Result<String, GraphError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Serialize the graph inputs that affect checkpoint generation.
    ///
    /// Runtime revision and checkpoint lifecycle state are intentionally
    /// omitted. Registering a checkpoint invalidates downstream caches and
    /// therefore changes the revision, but must not make the generation that
    /// just registered that state appear stale.
    pub fn to_dependency_json(&self) -> Result<String, GraphError> {
        Ok(serde_json::to_string_pretty(&GraphDependencyDocument {
            nodes: &self.nodes,
            edges: &self.edges,
        })?)
    }

    pub fn from_json(json: &str, registry: NodeRegistry) -> Result<Self, GraphError> {
        let graph = serde_json::from_str::<Graph>(json)?.with_registry(registry);
        graph.validate()?;
        Ok(graph)
    }

    pub fn from_json_with_artifact_store(
        json: &str,
        registry: NodeRegistry,
        artifact_store: ArtifactStore,
    ) -> Result<Self, GraphError> {
        let graph = serde_json::from_str::<Graph>(json)?
            .with_registry(registry)
            .with_artifact_store(artifact_store.clone());
        graph.validate()?;
        graph.validate_checkpoint_artifacts(&artifact_store)?;
        Ok(graph)
    }

    pub(crate) fn validate_checkpoint_artifacts(
        &self,
        store: &ArtifactStore,
    ) -> Result<(), GraphError> {
        let checkpoints = self
            .checkpoints
            .lock()
            .map_err(|_| GraphError::Checkpoint(CheckpointError::StorePoisoned))?
            .clone();
        for checkpoint in checkpoints.values() {
            if checkpoint.committed_artifact_id().is_some()
                && checkpoint.committed_artifact(store)?.is_none()
            {
                return Err(GraphError::Checkpoint(CheckpointError::NoCommittedArtifact));
            }
        }
        Ok(())
    }

    fn evaluate_port_value(
        &self,
        node_id: &NodeId,
        port: &str,
        context: &EvaluationContext,
        generation_target: Option<&NodeId>,
        state: &mut EvaluationState<'_>,
    ) -> Result<Option<Value>, GraphError> {
        let Some(edge) = self
            .edges
            .iter()
            .find(|edge| edge.to_node == *node_id && edge.to_port == port)
        else {
            return Ok(None);
        };
        let upstream = self.evaluate_node(
            &edge.from_node,
            Some(&edge.from_port),
            context,
            generation_target,
            state,
        )?;
        upstream
            .result
            .outputs
            .get(&edge.from_port)
            .cloned()
            .map(Some)
            .ok_or_else(|| GraphError::MissingOutput {
                node: edge.from_node.clone(),
                port: edge.from_port.clone(),
            })
    }

    fn evaluate_node(
        &self,
        node_id: &NodeId,
        requested_output: Option<&str>,
        context: &EvaluationContext,
        generation_target: Option<&NodeId>,
        state: &mut EvaluationState<'_>,
    ) -> Result<EvaluatedNode, GraphError> {
        state.check_cancelled()?;
        let node = self
            .nodes
            .get(node_id)
            .ok_or_else(|| GraphError::MissingNode(node_id.clone()))?;
        let capability = node.descriptor.select_execution_capability(context);
        let mut execution_context = match capability {
            Some(ExecutionCapability::FullFrame) => EvaluationContext {
                requested_region: None,
                tile: TileCoord::default(),
                ..context.clone()
            },
            _ => context.clone(),
        };
        if node.descriptor.supports(ExecutionCapability::MipInvariant) {
            execution_context.mip_level = 0;
        }
        execution_context.cancellation = Some(state.cancellation.clone());
        let memo_key = MemoKey {
            node_id: node_id.clone(),
            requested_output: (node.descriptor.evaluation_policy
                == EvaluationPolicy::ManualCheckpoint)
                .then(|| requested_output.map(str::to_owned))
                .flatten(),
            requested_region: execution_context.requested_region(),
            tile: execution_context.tile(),
            mip_level: execution_context.mip_level(),
            source_image_mip: execution_context.source_image_mip(),
            quality: execution_context.quality(),
            backend: backend_identity(&execution_context),
        };
        if let Some(result) = state.memo.get(&memo_key) {
            return Ok(result.clone());
        }
        if !state.visiting.insert(node_id.clone()) {
            return Err(GraphError::CycleDetected);
        }
        let mut effective_parameters = node.parameters.clone();
        for parameter in &node.descriptor.parameters {
            if let Some(over) = context.parameter_override(node_id.as_str(), &parameter.id)
                && over.parameter_type() == parameter.parameter_type
            {
                effective_parameters.insert(parameter.id.clone(), over.clone());
            }
        }
        let mut included: Option<BTreeSet<String>> = None;
        if !node.descriptor.lazy_inputs.is_empty() {
            let mut selected = BTreeSet::new();
            for gate in &node.descriptor.lazy_inputs {
                selected.extend(gate.required.iter().cloned());
                let selector = self.evaluate_port_value(
                    node_id,
                    &gate.selector,
                    &execution_context,
                    generation_target,
                    state,
                )?;
                selected.extend(gate_inputs(gate, selector.as_ref()));
            }
            included = Some(selected);
        }
        let mut inputs = Inputs::new();
        let mut upstream_values = BTreeMap::new();
        let mut upstream_hasher = DefaultHasher::new();
        backend_identity(&execution_context).hash(&mut upstream_hasher);
        hash_evaluation_context(&execution_context, &mut upstream_hasher);
        for edge in self.edges.iter().filter(|edge| edge.to_node == *node_id) {
            if included
                .as_ref()
                .is_some_and(|selected| !selected.contains(&edge.to_port))
            {
                continue;
            }
            let upstream = self.evaluate_node(
                &edge.from_node,
                Some(&edge.from_port),
                &execution_context,
                generation_target,
                state,
            )?;
            let value = upstream
                .result
                .outputs
                .get(&edge.from_port)
                .cloned()
                .ok_or_else(|| GraphError::MissingOutput {
                    node: edge.from_node.clone(),
                    port: edge.from_port.clone(),
                })?;
            upstream_values.insert(
                format!("{}:{}->{}", edge.from_node, edge.from_port, edge.to_port),
                value.clone(),
            );
            edge.from_node.as_str().hash(&mut upstream_hasher);
            edge.from_port.hash(&mut upstream_hasher);
            edge.to_port.hash(&mut upstream_hasher);
            upstream.output_hash.hash(&mut upstream_hasher);
            if node.descriptor.input(&edge.to_port).is_none()
                && node.exposed_parameters.contains(&edge.to_port)
            {
                let parameter = node.descriptor.parameter(&edge.to_port).ok_or_else(|| {
                    GraphError::Evaluation {
                        node: node_id.clone(),
                        source: NodeError::InvalidParameter(edge.to_port.clone()),
                    }
                })?;
                let converted =
                    value_to_parameter(&value, parameter.parameter_type).ok_or_else(|| {
                        GraphError::Evaluation {
                            node: node_id.clone(),
                            source: NodeError::InvalidParameter(edge.to_port.clone()),
                        }
                    })?;
                effective_parameters.insert(edge.to_port.clone(), converted);
                continue;
            }
            let coerced = match target_input_type(node, &edge.to_port) {
                Some(expected) => coerce_value(value.clone(), &expected).ok_or_else(|| {
                    GraphError::TypeMismatch {
                        expected,
                        actual: value.data_type().to_owned(),
                    }
                })?,
                None => value,
            };
            inputs.insert(edge.to_port.clone(), coerced);
        }
        for port in &node.descriptor.inputs {
            if port.required && !inputs.contains_key(&port.id) {
                if included
                    .as_ref()
                    .is_some_and(|selected| !selected.contains(&port.id))
                {
                    continue;
                }
                return Err(GraphError::Evaluation {
                    node: node_id.clone(),
                    source: NodeError::MissingInput(port.id.clone()),
                });
            }
        }
        state.check_cancelled()?;
        if node.descriptor.evaluation_policy == EvaluationPolicy::ManualCheckpoint
            && generation_target != Some(node_id)
        {
            let requested_output = requested_output.ok_or_else(|| GraphError::MissingPort {
                node: node_id.clone(),
                port: "<requested output>".to_owned(),
            })?;
            let dependency_hash = manual_dependency_hash(
                node,
                requested_output,
                &effective_parameters,
                &upstream_values,
                &execution_context,
            );
            let value = self.resolve_registered_checkpoint(
                node_id,
                dependency_hash,
                node.descriptor.version,
            )?;
            state.check_cancelled()?;
            let output = node.descriptor.output(requested_output).ok_or_else(|| {
                GraphError::MissingPort {
                    node: node_id.clone(),
                    port: requested_output.to_owned(),
                }
            })?;
            if !types_compatible(&output.data_type, value.data_type()) {
                return Err(GraphError::TypeMismatch {
                    expected: output.data_type.clone(),
                    actual: value.data_type().to_owned(),
                });
            }
            let evaluated = EvaluatedNode {
                output_hash: hash_node_result(&NodeResult::single(requested_output, value.clone())),
                result: NodeResult::single(requested_output, value),
            };
            state.visiting.remove(node_id);
            state.memo.insert(memo_key, evaluated.clone());
            return Ok(evaluated);
        }
        let cache_key = CacheKey::new(
            node.id.as_str(),
            node.descriptor.version,
            hash_parameters(&effective_parameters),
            hash_output_schema(node),
            upstream_hasher.finish(),
            execution_context.requested_region().unwrap_or_default(),
            execution_context.tile(),
            execution_context.mip_level(),
            execution_context.quality(),
            backend_identity_hash(&execution_context),
        );
        let current_revision = self.graph_revision();
        if generation_target != Some(node_id)
            && let Ok(cache) = self.render_cache.lock()
            && let Some(cached) =
                cache.get_value_current::<EvaluatedNode>(&cache_key, current_revision)
        {
            state.visiting.remove(node_id);
            state.memo.insert(memo_key, cached.as_ref().clone());
            return Ok(cached.as_ref().clone());
        }
        let cached = (generation_target != Some(node_id))
            .then(|| {
                self.render_cache.lock().ok().map(|cache| {
                    (
                        cache.get_current(&cache_key, current_revision),
                        cache.get_mask_current(&cache_key, current_revision),
                    )
                })
            })
            .flatten();
        if let Some((cached_image, cached_mask)) = cached
            && let Some(result) = cached_node_result(node, cached_image, cached_mask)
        {
            let evaluated = EvaluatedNode {
                output_hash: hash_node_result(&result),
                result,
            };
            state.visiting.remove(node_id);
            state.memo.insert(memo_key.clone(), evaluated.clone());
            return Ok(evaluated);
        }
        state.check_cancelled()?;
        let diagnostics = std::env::var_os("RAWWEAVE_NODE_DIAGNOSTICS").is_some();
        let evaluation_started = diagnostics.then(std::time::Instant::now);
        let result = if node.type_id == "core.imageset-map"
            && inputs
                .values()
                .any(|value| matches!(value, Value::ImageSet(_)))
        {
            self.evaluate_image_set_map(
                node,
                &inputs,
                &effective_parameters,
                &execution_context,
                state.cancellation,
            )?
        } else {
            let instance = self.registry.instantiate(&node.type_id).ok_or_else(|| {
                GraphError::UnknownNodeType {
                    type_id: node.type_id.clone(),
                }
            })?;
            instance
                .evaluate(&inputs, &effective_parameters, &execution_context)
                .map_err(|source| GraphError::Evaluation {
                    node: node_id.clone(),
                    source,
                })?
        };
        state.check_cancelled()?;
        let evaluation_elapsed = evaluation_started.map(|started| started.elapsed());
        let hashing_started = diagnostics.then(std::time::Instant::now);
        let evaluated = EvaluatedNode {
            output_hash: hash_node_result(&result),
            result,
        };
        state.check_cancelled()?;
        if let (Some(evaluation_elapsed), Some(hashing_started)) =
            (evaluation_elapsed, hashing_started)
        {
            eprintln!(
                "graph {:?} {:?}: evaluate {:.2} ms, output hash {:.2} ms",
                node.id.as_str(),
                node.type_id,
                evaluation_elapsed.as_secs_f64() * 1000.0,
                hashing_started.elapsed().as_secs_f64() * 1000.0
            );
        }
        if generation_target == Some(node_id) {
            state.visiting.remove(node_id);
            state.memo.insert(memo_key, evaluated.clone());
            return Ok(evaluated);
        }
        if let Some(image) = single_image(&evaluated.result) {
            let render = RenderResult::new(image.clone(), current_revision);
            if let Ok(mut cache) = self.render_cache.lock() {
                cache.insert_if_current(cache_key, render, current_revision);
            }
        } else if let Some(mask) = single_mask(&evaluated.result) {
            let render = MaskRenderResult::new(mask.clone(), current_revision);
            if let Ok(mut cache) = self.render_cache.lock() {
                cache.insert_mask_if_current(cache_key, render, current_revision);
            }
        } else if let Some(bytes) = raw_result_payload_bytes(&evaluated.result)
            && let Ok(mut cache) = self.render_cache.lock()
        {
            cache.insert_value_if_current(
                cache_key,
                Arc::new(evaluated.clone()),
                bytes,
                current_revision,
                current_revision,
            );
        }
        state.visiting.remove(node_id);
        state.memo.insert(memo_key, evaluated.clone());
        Ok(evaluated)
    }

    fn evaluate_image_set_map(
        &self,
        node: &GraphNode,
        inputs: &Inputs,
        parameters: &rawweave_node_api::Parameters,
        context: &EvaluationContext,
        cancellation: &CancellationToken,
    ) -> Result<NodeResult, GraphError> {
        let set = inputs
            .values()
            .find_map(|value| match value {
                Value::ImageSet(set) => Some(set),
                _ => None,
            })
            .ok_or_else(|| GraphError::Evaluation {
                node: node.id.clone(),
                source: NodeError::MissingInput("images".to_owned()),
            })?;
        set.validate().map_err(|error| GraphError::Evaluation {
            node: node.id.clone(),
            source: NodeError::Message(error.to_string()),
        })?;

        let works = set
            .members()
            .iter()
            .map(|member| MemberWork::new(member.id.clone(), member.clone()))
            .collect::<Vec<_>>();
        let order = set.order();
        let shared_metadata = set.shared_metadata().clone();
        let member_shared_metadata = shared_metadata.clone();
        let alignment = set.alignment();
        let base_inputs = inputs.clone();
        let base_context = context.clone();
        let node_id = node.id.as_str().to_owned();
        let node_type = node.type_id.clone();
        let node_version = node.descriptor.version;
        let parameter_hash = hash_parameters(parameters);
        let registry = self.registry.clone();
        let render_cache = Arc::clone(&self.render_cache);

        let mapped_members = self
            .collection_scheduler
            .run(
                "map",
                &works,
                cancellation,
                move |member_id,
                      member,
                      worker_cancellation|
                      -> Result<rawweave_node_api::ImageSetMember, String> {
                    let singleton = rawweave_node_api::ImageSet::new(order, vec![member.clone()])
                        .map_err(|error| error.to_string())?
                        .with_shared_metadata(member_shared_metadata.clone());
                    let mut member_inputs = base_inputs.clone();
                    for value in member_inputs.values_mut() {
                        if matches!(value, Value::ImageSet(_)) {
                            *value = Value::ImageSet(singleton.clone());
                        }
                    }
                    let mut member_context = base_context.clone();
                    member_context.source_image_set = Some(singleton.clone());
                    member_context.cancellation = Some(worker_cancellation.clone());

                    let mut upstream_hasher = StableHasher::default();
                    for (port, value) in &member_inputs {
                        if !matches!(value, Value::ImageSet(_)) {
                            port.hash(&mut upstream_hasher);
                            hash_value(value, &mut upstream_hasher);
                        }
                    }
                    hash_stable_context(&member_context, &mut upstream_hasher);
                    let cache_key = MemberCacheKey::new(
                        node_id.clone(),
                        node_version,
                        member_id,
                        upstream_hasher.finish(),
                        parameter_hash,
                    );

                    if let Ok(cache) = render_cache.lock()
                        && let Some(image) = cache.get_member(&cache_key)
                    {
                        let mut cached = member.clone();
                        cached.image = image.as_ref().clone();
                        return Ok(cached);
                    }
                    if worker_cancellation.is_cancelled() {
                        return Ok(member.clone());
                    }

                    let instance = registry
                        .instantiate(&node_type)
                        .ok_or_else(|| format!("node type '{node_type}' is not registered"))?;
                    let result = instance.evaluate(&member_inputs, parameters, &member_context);
                    if worker_cancellation.is_cancelled() {
                        return Ok(member.clone());
                    }
                    let result = result.map_err(|error| error.to_string())?;
                    let output_set = result.outputs.values().find_map(|value| match value {
                        Value::ImageSet(set) => Some(set),
                        _ => None,
                    });
                    let output_member = output_set
                        .and_then(|set| set.member_at(0))
                        .ok_or_else(|| "map node did not produce an ImageSet member".to_owned())?;
                    let mapped = output_member.clone();
                    if let Ok(mut cache) = render_cache.lock() {
                        cache.insert_member(cache_key, Arc::new(mapped.image.clone()));
                    }
                    Ok(mapped)
                },
            )
            .map_err(GraphError::from)?;

        let mapped_set = rawweave_node_api::ImageSet::new(order, mapped_members)
            .map_err(|error| GraphError::Evaluation {
                node: node.id.clone(),
                source: NodeError::Message(error.to_string()),
            })?
            .with_shared_metadata(shared_metadata)
            .with_alignment(alignment);
        mapped_set
            .validate()
            .map_err(|error| GraphError::Evaluation {
                node: node.id.clone(),
                source: NodeError::Message(error.to_string()),
            })?;
        let outputs = node
            .descriptor
            .outputs
            .iter()
            .map(|output| (output.id.clone(), Value::ImageSet(mapped_set.clone())))
            .collect();
        Ok(NodeResult::new(outputs))
    }

    fn resolve_registered_checkpoint(
        &self,
        node_id: &NodeId,
        dependency_hash: String,
        node_version: u32,
    ) -> Result<Value, GraphError> {
        let mut checkpoints = self
            .checkpoints
            .lock()
            .map_err(|_| GraphError::Checkpoint(CheckpointError::StorePoisoned))?;
        let checkpoint = checkpoints
            .get_mut(node_id)
            .ok_or(GraphError::Checkpoint(CheckpointError::NoCommittedArtifact))?;
        if checkpoint.node_id != node_id.as_str() {
            return Err(GraphError::Checkpoint(CheckpointError::InvalidProvenance(
                "checkpoint belongs to a different node".to_owned(),
            )));
        }
        if checkpoint.node_version != node_version {
            return Err(GraphError::Checkpoint(
                CheckpointError::NodeVersionMismatch {
                    expected: node_version,
                    actual: checkpoint.node_version,
                },
            ));
        }
        checkpoint.set_dependency_hash(dependency_hash);
        let artifact = checkpoint
            .committed_artifact(&self.artifact_store)?
            .ok_or(CheckpointError::NoCommittedArtifact)?;
        Ok(artifact.payload.to_value())
    }

    fn invalidate_nodes(&self, node_ids: &BTreeSet<NodeId>) {
        if let Ok(mut cache) = self.render_cache.lock() {
            cache.invalidate_nodes(node_ids.iter().map(NodeId::as_str));
        }
    }
    fn has_cycle(&self) -> bool {
        let mut adjacency: BTreeMap<&NodeId, Vec<&NodeId>> = BTreeMap::new();
        for edge in &self.edges {
            adjacency
                .entry(&edge.from_node)
                .or_default()
                .push(&edge.to_node);
        }
        let mut visiting = BTreeSet::new();
        let mut visited = BTreeSet::new();
        self.nodes
            .keys()
            .any(|node| has_cycle_from(node, &adjacency, &mut visiting, &mut visited))
    }

    fn bump_revision(&mut self) {
        self.revision = self.revision.saturating_add(1);
        let revision = self.graph_revision();
        if let Ok(mut cache) = self.render_cache.lock() {
            cache.restamp_revision(revision);
        }
    }
}

fn manual_dependency_hash(
    node: &GraphNode,
    requested_output: &str,
    parameters: &rawweave_node_api::Parameters,
    upstream_values: &BTreeMap<String, Value>,
    context: &EvaluationContext,
) -> String {
    let mut hasher = StableHasher::default();
    hash_field(&mut hasher, b"rawweave-manual-checkpoint-v1");
    hash_field(&mut hasher, node.id.as_str().as_bytes());
    hash_field(&mut hasher, node.type_id.as_bytes());
    node.descriptor.version.hash(&mut hasher);
    hash_field(&mut hasher, requested_output.as_bytes());
    hash_stable_parameters(parameters, &mut hasher);
    for (edge, value) in upstream_values {
        hash_field(&mut hasher, edge.as_bytes());
        hash_stable_value(value, &mut hasher);
    }
    hash_stable_context(context, &mut hasher);
    hasher.finish_hex()
}

#[derive(Default)]
struct StableHasher(Sha256);

impl Hasher for StableHasher {
    fn finish(&self) -> u64 {
        let digest = self.0.clone().finalize();
        u64::from_be_bytes(digest[..8].try_into().expect("sha256 has eight bytes"))
    }

    fn write(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }
}

impl StableHasher {
    fn finish_hex(self) -> String {
        self.0
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

fn hash_field(hasher: &mut impl Hasher, bytes: &[u8]) {
    (bytes.len() as u64).to_be_bytes().hash(hasher);
    hasher.write(bytes);
}

fn hash_stable_parameters(parameters: &rawweave_node_api::Parameters, hasher: &mut impl Hasher) {
    for (id, value) in parameters {
        hash_field(hasher, id.as_bytes());
        match value {
            ParameterValue::Float(number) => {
                0_u8.hash(hasher);
                number.to_bits().hash(hasher);
            }
            ParameterValue::Integer(number) => {
                1_u8.hash(hasher);
                number.hash(hasher);
            }
            ParameterValue::Boolean(value) => {
                2_u8.hash(hasher);
                value.hash(hasher);
            }
            ParameterValue::String(value) => {
                3_u8.hash(hasher);
                hash_field(hasher, value.as_bytes());
            }
        }
    }
}

fn hash_stable_context(context: &EvaluationContext, hasher: &mut impl Hasher) {
    match context.source_image.as_ref() {
        Some(image) => {
            0_u8.hash(hasher);
            hash_stable_value(&Value::Image(image.clone()), hasher);
        }
        None => 1_u8.hash(hasher),
    }
    match context.source_image_set.as_ref() {
        Some(set) => {
            2_u8.hash(hasher);
            hash_stable_value(&Value::ImageSet(set.clone()), hasher);
        }
        None => 3_u8.hash(hasher),
    }
    match context.source_bytes.as_ref() {
        Some(bytes) => {
            2_u8.hash(hasher);
            hash_field(hasher, bytes);
        }
        None => 3_u8.hash(hasher),
    }
    match context.source_path.as_ref() {
        Some(path) => {
            4_u8.hash(hasher);
            hash_field(hasher, path.as_os_str().to_string_lossy().as_bytes());
        }
        None => 5_u8.hash(hasher),
    }
    for (id, value) in &context.external_inputs {
        hash_field(hasher, id.as_bytes());
        hash_stable_value(value, hasher);
    }
    for (id, bytes) in &context.assets {
        hash_field(hasher, id.as_bytes());
        hash_field(hasher, bytes);
    }
    for ((node_id, parameter_id), value) in &context.parameter_overrides {
        hash_field(hasher, node_id.as_bytes());
        hash_field(hasher, parameter_id.as_bytes());
        hash_stable_parameter(value, hasher);
    }
    context.requested_region().hash(hasher);
    context.tile().hash(hasher);
    context.mip_level().hash(hasher);
    if context.source_image_mip() > 0 {
        context.source_image_mip().hash(hasher);
    }
    context.quality().hash(hasher);
    context
        .render_context()
        .map(|render_context| render_context.gpu_available())
        .hash(hasher);
}

fn hash_stable_parameter(value: &ParameterValue, hasher: &mut impl Hasher) {
    hash_stable_parameters(
        &[("value".to_owned(), value.clone())].into_iter().collect(),
        hasher,
    );
}

fn hash_stable_value(value: &Value, hasher: &mut impl Hasher) {
    match value {
        Value::Image(image) => {
            0_u8.hash(hasher);
            image.dimensions().hash(hasher);
            image.origin().hash(hasher);
            image.pixel_format().hash(hasher);
            image.color_metadata().hash(hasher);
            for pixel in image.pixels() {
                for channel in pixel {
                    channel.to_bits().hash(hasher);
                }
            }
        }
        Value::ImageSet(set) => {
            25_u8.hash(hasher);
            hash_stable_image_set(set, hasher);
        }
        _ => hash_value(value, hasher),
    }
}

fn hash_evaluation_context(context: &EvaluationContext, hasher: &mut impl Hasher) {
    if context.source_image_mip() > 0 {
        8_u8.hash(hasher);
        context.source_image_mip().hash(hasher);
    }
    match context.source_image.as_ref() {
        Some(source_image) => {
            0_u8.hash(hasher);
            hash_image(source_image, hasher);
        }
        None => 1_u8.hash(hasher),
    }
    match context.source_image_set.as_ref() {
        Some(source_image_set) => {
            2_u8.hash(hasher);
            hash_image_set(source_image_set, hasher);
        }
        None => 3_u8.hash(hasher),
    }
    match context.source_bytes.as_ref() {
        Some(source_bytes) => {
            2_u8.hash(hasher);
            source_bytes.hash(hasher);
        }
        None => 3_u8.hash(hasher),
    }
    match context.source_path.as_ref() {
        Some(source_path) => {
            4_u8.hash(hasher);
            source_path.as_os_str().hash(hasher);
        }
        None => 5_u8.hash(hasher),
    }
    6_u8.hash(hasher);
    for (id, value) in &context.external_inputs {
        id.hash(hasher);
        hash_value(value, hasher);
    }
    7_u8.hash(hasher);
    for (id, bytes) in &context.assets {
        id.hash(hasher);
        bytes.hash(hasher);
    }
}

fn backend_identity(context: &EvaluationContext) -> BackendIdentity {
    match context.render_context() {
        None => BackendIdentity::NoRenderContext,
        Some(render_context) => render_context.gpu().map_or(BackendIdentity::Cpu, |gpu| {
            BackendIdentity::Gpu(gpu.context_id())
        }),
    }
}

fn backend_identity_hash(context: &EvaluationContext) -> u64 {
    let mut hasher = DefaultHasher::new();
    backend_identity(context).hash(&mut hasher);
    hasher.finish()
}

/// Resolve the expected graph data type for a connection target, accepting
/// either a static input port or an exposed parameter of the same id.
fn target_input_type(node: &GraphNode, port: &str) -> Option<String> {
    if let Some(descriptor) = node.descriptor.input(port) {
        return Some(descriptor.data_type.clone());
    }
    node.exposed_parameters
        .contains(port)
        .then(|| node.descriptor.parameter(port))
        .flatten()
        .map(|parameter| parameter_data_type(parameter.parameter_type).to_owned())
}

fn parameter_data_type(parameter_type: ParameterType) -> &'static str {
    match parameter_type {
        ParameterType::Float => "value.Float",
        ParameterType::Integer => "value.Integer",
        ParameterType::Boolean => "value.Boolean",
        ParameterType::String => "value.String",
    }
}

/// Two ports may connect when their types match, when either side is the
/// `core.Any` wildcard used by routing nodes, or for the documented safe
/// conversions: integer/float numerics and boolean/condition predicates.
/// Connection compatibility shared by graph validation and editor discovery filters.
pub fn types_compatible(expected: &str, actual: &str) -> bool {
    expected == actual
        || expected == ANY_TYPE
        || actual == ANY_TYPE
        || matches!(
            (expected, actual),
            ("value.Float", "value.Integer")
                | ("value.Integer", "value.Float")
                | ("value.Condition", "value.Boolean")
                | ("value.Boolean", "value.Condition")
        )
}

/// Convert an upstream value to the type a downstream input port expects.
fn coerce_value(value: Value, expected: &str) -> Option<Value> {
    if expected == ANY_TYPE || value.data_type() == expected {
        return Some(value);
    }
    match (expected, value) {
        ("value.Float", Value::Integer(number)) => Some(Value::Float(number as f32)),
        ("value.Integer", Value::Float(number)) if number.fract() == 0.0 => {
            Some(Value::Integer(number as i64))
        }
        ("value.Condition", Value::Boolean(value)) => Some(Value::Condition(value)),
        ("value.Boolean", Value::Condition(value)) => Some(Value::Boolean(value)),
        _ => None,
    }
}

/// Convert a connected control value into a stored parameter value.
fn value_to_parameter(value: &Value, parameter_type: ParameterType) -> Option<ParameterValue> {
    match (parameter_type, value) {
        (ParameterType::Float, Value::Float(number)) => Some(ParameterValue::Float(*number)),
        (ParameterType::Float, Value::Integer(number)) => {
            Some(ParameterValue::Float(*number as f32))
        }
        (ParameterType::Integer, Value::Integer(number)) => Some(ParameterValue::Integer(*number)),
        (ParameterType::Integer, Value::Float(number)) if number.fract() == 0.0 => {
            Some(ParameterValue::Integer(*number as i64))
        }
        (ParameterType::Boolean, Value::Boolean(value)) => Some(ParameterValue::Boolean(*value)),
        (ParameterType::Boolean, Value::Condition(value)) => Some(ParameterValue::Boolean(*value)),
        (ParameterType::String, Value::String(value)) => {
            Some(ParameterValue::String(value.clone()))
        }
        (ParameterType::String, Value::Enum(value)) => Some(ParameterValue::String(value.clone())),
        _ => None,
    }
}

/// Decide which input ports a lazy gate requires for the observed selector.
fn gate_inputs(gate: &LazyInputGate, selector: Option<&Value>) -> Vec<String> {
    let Some(selector) = selector else {
        return Vec::new();
    };
    gate.branches
        .iter()
        .find(|branch| lazy_condition_matches(&branch.condition, selector))
        .map(|branch| branch.inputs.clone())
        .unwrap_or_default()
}

fn lazy_condition_matches(condition: &LazyCondition, selector: &Value) -> bool {
    match (condition, selector) {
        (LazyCondition::True, Value::Condition(value) | Value::Boolean(value)) => *value,
        (LazyCondition::False, Value::Condition(value) | Value::Boolean(value)) => !*value,
        (LazyCondition::Index(index), Value::Integer(value)) => i64::from(*index) == *value,
        (LazyCondition::Index(index), Value::Float(value)) => {
            value.fract() == 0.0 && *value as i64 == i64::from(*index)
        }
        (LazyCondition::Key(key), Value::String(value) | Value::Enum(value)) => key == value,
        _ => false,
    }
}

fn cached_node_result(
    node: &GraphNode,
    cached_image: Option<RenderResult>,
    cached_mask: Option<MaskRenderResult>,
) -> Option<NodeResult> {
    // Raster caches are populated only for singleton results. A descriptor may
    // additionally declare an alternative typed output (Image versus Scene RGB).
    let (data_type, value) = if let Some(cached) = cached_image {
        ("core.Image", Value::Image(cached.image.as_ref().clone()))
    } else {
        let cached = cached_mask?;
        ("core.Mask", Value::Mask(cached.mask.as_ref().clone()))
    };
    let mut matching = node
        .descriptor
        .outputs
        .iter()
        .filter(|output| output.data_type == data_type);
    let output = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    Some(NodeResult::single(output.id.clone(), value))
}

fn single_image(result: &NodeResult) -> Option<&rawweave_image::Image> {
    (result.outputs.len() == 1)
        .then(|| result.outputs.values().next())
        .flatten()
        .and_then(|value| match value {
            Value::Image(image) => Some(image),
            _ => None,
        })
}

fn single_mask(result: &NodeResult) -> Option<&rawweave_image::Mask> {
    (result.outputs.len() == 1)
        .then(|| result.outputs.values().next())
        .flatten()
        .and_then(|value| match value {
            Value::Mask(mask) => Some(mask),
            _ => None,
        })
}

fn hash_output_schema(node: &GraphNode) -> u64 {
    let mut hasher = DefaultHasher::new();
    for output in &node.descriptor.outputs {
        output.id.hash(&mut hasher);
        output.name.hash(&mut hasher);
        output.data_type.hash(&mut hasher);
    }
    hasher.finish()
}

fn hash_parameters(parameters: &rawweave_node_api::Parameters) -> u64 {
    let mut hasher = DefaultHasher::new();
    for (id, value) in parameters {
        id.hash(&mut hasher);
        match value {
            ParameterValue::Float(number) => {
                0_u8.hash(&mut hasher);
                number.to_bits().hash(&mut hasher);
            }
            ParameterValue::Integer(number) => {
                3_u8.hash(&mut hasher);
                number.hash(&mut hasher);
            }
            ParameterValue::Boolean(value) => {
                1_u8.hash(&mut hasher);
                value.hash(&mut hasher);
            }
            ParameterValue::String(value) => {
                2_u8.hash(&mut hasher);
                value.hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

/// RAW/color outputs cannot be reconstructed from the image-only cache. Keep
/// their complete result and fingerprint under the same payload/FIFO budget.
/// Shared buffers are counted per output (conservative), not by pointer identity.
fn raw_result_payload_bytes(result: &NodeResult) -> Option<usize> {
    if !result.outputs.values().any(|value| {
        matches!(
            value,
            Value::RawFrame(_) | Value::Mosaic(_) | Value::SceneLinearRGB(_) | Value::DisplayRGB(_)
        )
    }) {
        return None;
    }
    fn metadata_bytes(value: &impl serde::Serialize) -> Option<usize> {
        // Account conservatively for owned strings/collections, without ever
        // serializing pixel or sample arrays.
        Some(serde_json::to_vec(value).ok()?.len().saturating_mul(32))
    }
    result.outputs.iter().try_fold(
        std::mem::size_of::<EvaluatedNode>(),
        |bytes, (port, value)| {
            let payload = match value {
                Value::RawFrame(frame) => std::mem::size_of_val(frame.mosaic().samples())
                    .saturating_add(metadata_bytes(&(
                        frame.camera(),
                        frame.profile(),
                        frame.lens_profile(),
                        frame.exif(),
                    ))?)
                    .saturating_add(frame.embedded_preview_bytes().map_or(0, <[u8]>::len)),
                Value::Mosaic(mosaic) => std::mem::size_of_val(mosaic.samples()),
                Value::SceneLinearRGB(scene) => std::mem::size_of_val(scene.pixels())
                    .saturating_add(metadata_bytes(&scene.working_space())?),
                Value::DisplayRGB(display) => std::mem::size_of_val(display.pixels())
                    .saturating_add(metadata_bytes(&display.working_space())?),
                Value::CameraMetadata(metadata) => metadata_bytes(metadata)?,
                Value::ExifMetadata(metadata) => metadata_bytes(metadata)?,
                Value::CameraProfile(profile) => metadata_bytes(profile)?,
                Value::LensProfile(profile) => metadata_bytes(profile)?,
                Value::EmbeddedPreview(preview) => preview
                    .bytes()
                    .map_or(0, <[u8]>::len)
                    .saturating_add(preview.mime_type().map_or(0, str::len)),
                _ => return None,
            };
            Some(
                bytes
                    .saturating_add(port.len())
                    .saturating_add(std::mem::size_of::<Value>())
                    .saturating_add(payload),
            )
        },
    )
}

fn hash_node_result(result: &NodeResult) -> u64 {
    let mut hasher = DefaultHasher::new();
    for (port, value) in &result.outputs {
        port.hash(&mut hasher);
        hash_value(value, &mut hasher);
    }
    hasher.finish()
}

fn hash_value(value: &Value, hasher: &mut impl Hasher) {
    match value {
        Value::Image(image) => {
            0_u8.hash(hasher);
            hash_image(image, hasher);
        }
        Value::ImageSet(set) => {
            25_u8.hash(hasher);
            hash_image_set(set, hasher);
        }
        Value::Mask(mask) => {
            19_u8.hash(hasher);
            mask.cache_identity().hash(hasher);
        }
        Value::MaskSet(set) => {
            20_u8.hash(hasher);
            for mask in set.masks() {
                mask.cache_identity().hash(hasher);
            }
        }
        Value::LabelMap(map) => {
            21_u8.hash(hasher);
            map.cache_identity().hash(hasher);
        }
        Value::ConfidenceMap(map) => {
            22_u8.hash(hasher);
            map.mask().cache_identity().hash(hasher);
        }
        Value::DepthMap(map) => {
            23_u8.hash(hasher);
            map.cache_identity().hash(hasher);
        }
        Value::RegionSet(set) => {
            24_u8.hash(hasher);
            set.regions().hash(hasher);
        }
        Value::Float(number) => {
            1_u8.hash(hasher);
            number.to_bits().hash(hasher);
        }
        Value::Integer(number) => {
            12_u8.hash(hasher);
            number.hash(hasher);
        }
        Value::Boolean(value) => {
            13_u8.hash(hasher);
            value.hash(hasher);
        }
        Value::String(value) => {
            14_u8.hash(hasher);
            value.hash(hasher);
        }
        Value::Enum(value) => {
            15_u8.hash(hasher);
            value.hash(hasher);
        }
        Value::Color(color) => {
            16_u8.hash(hasher);
            for channel in [color.red, color.green, color.blue, color.alpha] {
                channel.to_bits().hash(hasher);
            }
        }
        Value::Condition(value) => {
            17_u8.hash(hasher);
            value.hash(hasher);
        }
        Value::Metadata(metadata) => {
            18_u8.hash(hasher);
            hash_metadata(metadata, hasher);
        }
        Value::Bytes(bytes) => {
            2_u8.hash(hasher);
            bytes.hash(hasher);
        }
        Value::RawFrame(frame) => {
            3_u8.hash(hasher);
            hash_raw_frame(frame, hasher);
        }
        Value::Mosaic(mosaic) => {
            4_u8.hash(hasher);
            hash_mosaic(mosaic, hasher);
        }
        Value::SceneLinearRGB(scene) => {
            5_u8.hash(hasher);
            hash_scene_linear(scene, hasher);
        }
        Value::DisplayRGB(display) => {
            6_u8.hash(hasher);
            hash_display(display, hasher);
        }
        Value::CameraMetadata(metadata) => {
            7_u8.hash(hasher);
            hash_camera_metadata(metadata, hasher);
        }
        Value::ExifMetadata(metadata) => {
            8_u8.hash(hasher);
            for (key, value) in &metadata.tags {
                key.hash(hasher);
                value.hash(hasher);
            }
        }
        Value::CameraProfile(profile) => {
            9_u8.hash(hasher);
            hash_camera_profile(profile, hasher);
        }
        Value::LensProfile(profile) => {
            10_u8.hash(hasher);
            hash_lens_profile(profile, hasher);
        }
        Value::EmbeddedPreview(preview) => {
            11_u8.hash(hasher);
            hash_embedded_preview(preview, hasher);
        }
    }
}

fn hash_camera_profile(profile: &rawweave_raw::CameraProfile, hasher: &mut impl Hasher) {
    profile.make.hash(hasher);
    profile.model.hash(hasher);
    for row in &profile.xyz_to_camera {
        for value in row {
            value.to_bits().hash(hasher);
        }
    }
    for row in &profile.camera_to_xyz {
        for value in row {
            value.to_bits().hash(hasher);
        }
    }
}

fn hash_lens_profile(profile: &rawweave_raw::LensProfile, hasher: &mut impl Hasher) {
    profile.name.hash(hasher);
    for value in profile
        .radial_distortion
        .iter()
        .chain(profile.tangential_distortion.iter())
        .chain(profile.vignette.iter())
    {
        value.to_bits().hash(hasher);
    }
    profile.provenance.hash(hasher);
}

fn hash_embedded_preview(preview: &rawweave_raw::EmbeddedPreview, hasher: &mut impl Hasher) {
    preview.bytes().hash(hasher);
    preview.mime_type().hash(hasher);
}

fn hash_raw_frame(frame: &rawweave_raw::RawFrame, hasher: &mut impl Hasher) {
    hash_mosaic(frame.mosaic(), hasher);
    for level in frame.black_levels().iter().chain(frame.white_levels()) {
        level.to_bits().hash(hasher);
    }
    hash_camera_metadata(frame.camera(), hasher);
    hash_camera_profile(frame.profile(), hasher);
    match frame.lens_profile() {
        Some(profile) => {
            true.hash(hasher);
            hash_lens_profile(profile, hasher);
        }
        None => false.hash(hasher),
    }
    hash_embedded_preview(frame.embedded_preview(), hasher);
    for (key, value) in &frame.exif().tags {
        key.hash(hasher);
        value.hash(hasher);
    }
}

fn hash_mosaic(mosaic: &rawweave_raw::Mosaic, hasher: &mut impl Hasher) {
    mosaic.dimensions().hash(hasher);
    mosaic.bit_depth().hash(hasher);
    mosaic.orientation().hash(hasher);
    mosaic.cfa().width().hash(hasher);
    mosaic.cfa().height().hash(hasher);
    mosaic.cfa().colors().hash(hasher);
    // Runtime keys hash the same native-endian float bits in one bounded slice.
    hasher.write(bytemuck::cast_slice(mosaic.samples()));
}

fn hash_metadata(metadata: &rawweave_node_api::Metadata, hasher: &mut impl Hasher) {
    metadata.make.hash(hasher);
    metadata.model.hash(hasher);
    metadata.lens.hash(hasher);
    metadata.iso.hash(hasher);
    hash_optional_float(metadata.aperture, hasher);
    hash_optional_float(metadata.shutter_seconds, hasher);
    hash_optional_float(metadata.focal_length_mm, hasher);
    metadata.capture_time.hash(hasher);
    metadata.orientation.hash(hasher);
    metadata.rating.hash(hasher);
    for (key, value) in &metadata.tags {
        key.hash(hasher);
        value.hash(hasher);
    }
}

fn hash_camera_metadata(metadata: &rawweave_raw::CameraMetadata, hasher: &mut impl Hasher) {
    metadata.make.hash(hasher);
    metadata.model.hash(hasher);
    metadata.lens.hash(hasher);
    metadata.iso.hash(hasher);
    hash_optional_float(metadata.aperture, hasher);
    hash_optional_float(metadata.shutter_seconds, hasher);
    hash_optional_float(metadata.focal_length_mm, hasher);
    metadata.capture_time.hash(hasher);
    metadata.orientation.hash(hasher);
}

fn hash_optional_float(value: Option<f32>, hasher: &mut impl Hasher) {
    value.map(f32::to_bits).hash(hasher);
}

fn hash_scene_linear(scene: &rawweave_color::SceneLinearRGB, hasher: &mut impl Hasher) {
    scene.dimensions().hash(hasher);
    hash_working_space(&scene.working_space(), hasher);
    hasher.write(bytemuck::cast_slice(scene.pixels()));
    if let Some(sampling) = scene.sampling() {
        sampling.hash(hasher);
    }
}

fn hash_display(display: &rawweave_color::DisplayRGB, hasher: &mut impl Hasher) {
    display.dimensions().hash(hasher);
    hash_working_space(&display.working_space(), hasher);
    hasher.write(bytemuck::cast_slice(display.pixels()));
    if let Some(sampling) = display.sampling() {
        sampling.hash(hasher);
    }
}

fn hash_working_space(space: &rawweave_color::WorkingSpace, hasher: &mut impl Hasher) {
    match space {
        rawweave_color::WorkingSpace::CameraNative => 0_u8.hash(hasher),
        rawweave_color::WorkingSpace::Srgb => 1_u8.hash(hasher),
        rawweave_color::WorkingSpace::DisplayP3 => 2_u8.hash(hasher),
        rawweave_color::WorkingSpace::ProPhoto => 3_u8.hash(hasher),
        rawweave_color::WorkingSpace::Rec2020 => 4_u8.hash(hasher),
        rawweave_color::WorkingSpace::Custom(name) => {
            5_u8.hash(hasher);
            name.hash(hasher);
        }
    }
}

fn hash_image_set(set: &rawweave_node_api::ImageSet, hasher: &mut impl Hasher) {
    match set.order() {
        rawweave_node_api::ImageSetOrder::Ordered => 0_u8.hash(hasher),
        rawweave_node_api::ImageSetOrder::Unordered => 1_u8.hash(hasher),
    }
    for member in set.members() {
        member.id.hash(hasher);
        hash_image(&member.image, hasher);
        hash_metadata(&member.metadata, hasher);
        hash_image_set_source(member.source(), hasher);
    }
    hash_metadata(set.shared_metadata(), hasher);
    match set.alignment() {
        rawweave_node_api::AlignmentState::Unaligned => 0_u8.hash(hasher),
        rawweave_node_api::AlignmentState::Aligned {
            reference_member,
            transforms,
            provenance,
        } => {
            1_u8.hash(hasher);
            reference_member.hash(hasher);
            hash_alignment(&transforms, &provenance, hasher);
        }
    }
}

fn hash_stable_image_set(set: &rawweave_node_api::ImageSet, hasher: &mut impl Hasher) {
    match set.order() {
        rawweave_node_api::ImageSetOrder::Ordered => 0_u8.hash(hasher),
        rawweave_node_api::ImageSetOrder::Unordered => 1_u8.hash(hasher),
    }
    for member in set.members() {
        member.id.hash(hasher);
        member.image.dimensions().hash(hasher);
        member.image.origin().hash(hasher);
        member.image.pixel_format().hash(hasher);
        member.image.color_metadata().hash(hasher);
        for pixel in member.image.pixels() {
            for channel in pixel {
                channel.to_bits().hash(hasher);
            }
        }
        hash_metadata(&member.metadata, hasher);
        hash_image_set_source(member.source(), hasher);
    }
    hash_metadata(set.shared_metadata(), hasher);
    match set.alignment() {
        rawweave_node_api::AlignmentState::Unaligned => 0_u8.hash(hasher),
        rawweave_node_api::AlignmentState::Aligned {
            reference_member,
            transforms,
            provenance,
        } => {
            1_u8.hash(hasher);
            reference_member.hash(hasher);
            hash_alignment(&transforms, &provenance, hasher);
        }
    }
}

fn hash_image_set_source(
    source: Option<&rawweave_node_api::ImageSetSourceDescriptor>,
    hasher: &mut impl Hasher,
) {
    source
        .map(|source| (&source.path, &source.fingerprint))
        .hash(hasher);
}

fn hash_alignment(
    transforms: &BTreeMap<String, rawweave_node_api::AlignmentTransform>,
    provenance: &rawweave_node_api::AlignmentProvenance,
    hasher: &mut impl Hasher,
) {
    for (member_id, transform) in transforms {
        member_id.hash(hasher);
        transform.dx.hash(hasher);
        transform.dy.hash(hasher);
        transform.error.to_bits().hash(hasher);
    }
    provenance.algorithm.hash(hasher);
    provenance.version.hash(hasher);
    provenance.max_shift.hash(hasher);
}

fn hash_image(image: &rawweave_image::Image, hasher: &mut impl Hasher) {
    image.revision().hash(hasher);
    image.dimensions().hash(hasher);
    image.origin().hash(hasher);
    image.pixel_format().hash(hasher);
    image.color_metadata().hash(hasher);
    image.pixel_content_hash().hash(hasher);
}

fn has_cycle_from<'a>(
    node: &'a NodeId,
    adjacency: &BTreeMap<&'a NodeId, Vec<&'a NodeId>>,
    visiting: &mut BTreeSet<&'a NodeId>,
    visited: &mut BTreeSet<&'a NodeId>,
) -> bool {
    if visiting.contains(node) {
        return true;
    }
    if visited.contains(node) {
        return false;
    }
    visiting.insert(node);
    if adjacency.get(node).is_some_and(|children| {
        children
            .iter()
            .any(|child| has_cycle_from(child, adjacency, visiting, visited))
    }) {
        return true;
    }
    visiting.remove(node);
    visited.insert(node);
    false
}

#[cfg(test)]
mod hashing_tests {
    use super::*;

    #[derive(Default)]
    struct RecordingHasher {
        bytes: Vec<u8>,
        largest_write: usize,
    }

    impl Hasher for RecordingHasher {
        fn finish(&self) -> u64 {
            0
        }
        fn write(&mut self, bytes: &[u8]) {
            self.largest_write = self.largest_write.max(bytes.len());
            self.bytes.extend_from_slice(bytes);
        }
    }

    #[test]
    fn raw_color_hashing_batches_samples_without_changing_bit_identity() {
        let frame = rawweave_raw::DeterministicCorpus::bayer_12_bit();
        let scene = rawweave_color::SceneLinearRGB::from_pixels(
            2,
            1,
            vec![[-0.0, -0.5, 4.0], [0.0, 0.75, 2.0]],
        )
        .unwrap();
        let display = rawweave_color::DisplayRGB::new(
            scene.dimensions(),
            scene.pixels().to_vec(),
            scene.working_space(),
        )
        .unwrap();
        for value in [
            Value::Mosaic(frame.mosaic().clone()),
            Value::SceneLinearRGB(scene),
            Value::DisplayRGB(display),
        ] {
            let mut actual = RecordingHasher::default();
            let mut expected = RecordingHasher::default();
            let samples: Vec<f32> = match &value {
                Value::Mosaic(mosaic) => {
                    mosaic.dimensions().hash(&mut expected);
                    mosaic.bit_depth().hash(&mut expected);
                    mosaic.orientation().hash(&mut expected);
                    mosaic.cfa().width().hash(&mut expected);
                    mosaic.cfa().height().hash(&mut expected);
                    mosaic.cfa().colors().hash(&mut expected);
                    hash_mosaic(mosaic, &mut actual);
                    mosaic.samples().to_vec()
                }
                Value::SceneLinearRGB(scene) => {
                    scene.dimensions().hash(&mut expected);
                    hash_working_space(&scene.working_space(), &mut expected);
                    hash_scene_linear(scene, &mut actual);
                    scene.pixels().iter().flatten().copied().collect()
                }
                Value::DisplayRGB(display) => {
                    display.dimensions().hash(&mut expected);
                    hash_working_space(&display.working_space(), &mut expected);
                    hash_display(display, &mut actual);
                    display.pixels().iter().flatten().copied().collect()
                }
                _ => unreachable!(),
            };
            for sample in &samples {
                sample.to_bits().hash(&mut expected);
            }
            assert_eq!(actual.bytes, expected.bytes);
            assert_eq!(
                actual.largest_write,
                std::mem::size_of_val(samples.as_slice())
            );
        }
    }
}
