//! RAW processing nodes built on the common graph value and node APIs.

use std::sync::Arc;

use rawweave_color::{
    MatrixWorkingSpaceTransform, PreviewSampling,
    SceneLinearRGB, SrgbDisplayTransform, WorkingSpace, filmic_display_tone,
};
use rawweave_node_api::{
    EvaluationContext, ExecutionCapability, Inputs, NodeDescriptor, NodeError, NodeInstance,
    NodePack, NodeRegistry, NodeResult, ParameterDescriptor, ParameterValue, Parameters,
    PortDescriptor, Value,
};
use rawweave_raw::{
    CfaColor, FlashRawDecoder, LensProfile, Mosaic, RawDecoder, RawError, RawFrame,
};

const DECODE: &str = "raw.decode";
const BLACK_LEVEL: &str = "raw.black-level";
const WHITE_BALANCE: &str = "raw.white-balance";
const HIGHLIGHT_RECONSTRUCTION: &str = "raw.highlight-reconstruction";
const DEMOSAIC: &str = "raw.demosaic";
const CAMERA_TRANSFORM: &str = "raw.camera-transform";
const LENS_CORRECTION: &str = "raw.lens-correction";
const DISPLAY_TRANSFORM: &str = "raw.display-transform";

fn full_frame_capabilities(descriptor: &mut NodeDescriptor) {
    descriptor.capabilities = vec![ExecutionCapability::Cpu, ExecutionCapability::FullFrame];
    if matches!(
        descriptor.type_id.as_str(),
        DECODE | BLACK_LEVEL | WHITE_BALANCE | HIGHLIGHT_RECONSTRUCTION
    ) {
        descriptor
            .capabilities
            .push(ExecutionCapability::MipInvariant);
    }
}

/// Descriptor for the RAW Decode node.
pub fn raw_decode_descriptor() -> NodeDescriptor {
    let mut descriptor = NodeDescriptor::new(DECODE, "RAW Decode");
    descriptor.inputs.push(PortDescriptor::input(
        "bytes",
        "RAW Bytes",
        "core.Bytes",
        false,
    ));
    descriptor
        .outputs
        .push(PortDescriptor::output("frame", "RAW Frame", "raw.Frame"));
    descriptor
        .outputs
        .push(PortDescriptor::output("mosaic", "Mosaic", "raw.Mosaic"));
    descriptor.outputs.push(PortDescriptor::output(
        "camera",
        "Camera Metadata",
        "raw.CameraMetadata",
    ));
    descriptor.outputs.push(PortDescriptor::output(
        "camera_profile",
        "Camera Profile",
        "raw.CameraProfile",
    ));
    descriptor.outputs.push(PortDescriptor::output(
        "lens_profile",
        "Lens Profile",
        "raw.LensProfile",
    ));
    descriptor.outputs.push(PortDescriptor::output(
        "exif",
        "EXIF Metadata",
        "raw.ExifMetadata",
    ));
    descriptor.outputs.push(PortDescriptor::output(
        "preview",
        "Embedded Preview",
        "raw.EmbeddedPreview",
    ));
    full_frame_capabilities(&mut descriptor);
    descriptor
}

/// Descriptor for black-level normalization.
pub fn black_level_descriptor() -> NodeDescriptor {
    let mut descriptor = NodeDescriptor::new(BLACK_LEVEL, "Black Level");
    descriptor.inputs.push(PortDescriptor::input(
        "frame",
        "RAW Frame",
        "raw.Frame",
        true,
    ));
    descriptor
        .outputs
        .push(PortDescriptor::output("mosaic", "Mosaic", "raw.Mosaic"));
    full_frame_capabilities(&mut descriptor);
    descriptor
}

/// Descriptor for per-channel white balance gains.
pub fn white_balance_descriptor() -> NodeDescriptor {
    let mut descriptor = NodeDescriptor::new(WHITE_BALANCE, "White Balance");
    descriptor.inputs.push(PortDescriptor::input(
        "mosaic",
        "Mosaic",
        "raw.Mosaic",
        true,
    ));
    // Optional: when connected, the camera's as-shot multipliers are the starting point.
    descriptor.inputs.push(PortDescriptor::input(
        "frame",
        "RAW Frame",
        "raw.Frame",
        false,
    ));
    descriptor.parameters.push(ParameterDescriptor::float(
        "red_gain",
        "Red Gain",
        1.0,
        Some(0.0),
        None,
    ));
    descriptor.parameters.push(ParameterDescriptor::float(
        "green_gain",
        "Green Gain",
        1.0,
        Some(0.0),
        None,
    ));
    descriptor.parameters.push(ParameterDescriptor::float(
        "blue_gain",
        "Blue Gain",
        1.0,
        Some(0.0),
        None,
    ));
    descriptor.parameters.push(ParameterDescriptor::float(
        "temperature",
        "Temperature",
        0.0,
        Some(-2.0),
        Some(2.0),
    ));
    descriptor.parameters.push(ParameterDescriptor::float(
        "tint",
        "Tint",
        0.0,
        Some(-2.0),
        Some(2.0),
    ));
    descriptor
        .outputs
        .push(PortDescriptor::output("mosaic", "Mosaic", "raw.Mosaic"));
    full_frame_capabilities(&mut descriptor);
    descriptor
}

/// Descriptor for highlight recovery without scene-linear clipping.
pub fn highlight_reconstruction_descriptor() -> NodeDescriptor {
    let mut descriptor = NodeDescriptor::new(HIGHLIGHT_RECONSTRUCTION, "Highlight Reconstruction");
    descriptor.inputs.push(PortDescriptor::input(
        "mosaic",
        "Mosaic",
        "raw.Mosaic",
        true,
    ));
    descriptor.parameters.push(ParameterDescriptor::float(
        "threshold",
        "Threshold",
        1.0,
        Some(0.0),
        None,
    ));
    descriptor.parameters.push(ParameterDescriptor::float(
        "strength",
        "Recovery Strength",
        1.0,
        Some(0.0),
        Some(1.0),
    ));
    // "compress" is the legacy soft knee; "reconstruct" rebuilds clipped channels.
    descriptor
        .parameters
        .push(ParameterDescriptor::string("method", "Method", "compress"));
    descriptor
        .outputs
        .push(PortDescriptor::output("mosaic", "Mosaic", "raw.Mosaic"));
    full_frame_capabilities(&mut descriptor);
    descriptor
}

/// Descriptor for the initial bilinear CFA demosaic.
pub fn demosaic_descriptor() -> NodeDescriptor {
    let mut descriptor = NodeDescriptor::new(DEMOSAIC, "Demosaic");
    // "bilinear" is the legacy default; "malvar" is gradient-corrected (Bayer only).
    descriptor.parameters.push(ParameterDescriptor::string(
        "algorithm",
        "Algorithm",
        "bilinear",
    ));
    descriptor.inputs.push(PortDescriptor::input(
        "mosaic",
        "Mosaic",
        "raw.Mosaic",
        true,
    ));
    descriptor.outputs.push(PortDescriptor::output(
        "scene",
        "Scene Linear RGB",
        "color.SceneLinearRGB",
    ));
    full_frame_capabilities(&mut descriptor);
    descriptor
}

/// Descriptor for the camera-profile stage.
pub fn camera_transform_descriptor() -> NodeDescriptor {
    let mut descriptor = NodeDescriptor::new(CAMERA_TRANSFORM, "Camera Transform");
    descriptor.inputs.push(PortDescriptor::input(
        "scene",
        "Scene Linear RGB",
        "color.SceneLinearRGB",
        true,
    ));
    descriptor.inputs.push(PortDescriptor::input(
        "camera_profile",
        "Camera Profile",
        "raw.CameraProfile",
        false,
    ));
    descriptor.parameters.push(ParameterDescriptor::string(
        "working_space",
        "Working Space",
        "sRGB",
    ));
    // Off for legacy graphs: their input is not white-balanced against the matrix.
    descriptor.parameters.push(ParameterDescriptor::boolean(
        "white_balanced",
        "White-Balanced Input",
        false,
    ));
    descriptor.outputs.push(PortDescriptor::output(
        "scene",
        "Scene Linear RGB",
        "color.SceneLinearRGB",
    ));
    full_frame_capabilities(&mut descriptor);
    descriptor
}

/// Descriptor for lens correction.
pub fn lens_correction_descriptor() -> NodeDescriptor {
    let mut descriptor = NodeDescriptor::new(LENS_CORRECTION, "Lens Correction");
    descriptor.inputs.push(PortDescriptor::input(
        "scene",
        "Scene Linear RGB",
        "color.SceneLinearRGB",
        true,
    ));
    descriptor.inputs.push(PortDescriptor::input(
        "lens_profile",
        "Lens Profile",
        "raw.LensProfile",
        false,
    ));
    descriptor.outputs.push(PortDescriptor::output(
        "scene",
        "Scene Linear RGB",
        "color.SceneLinearRGB",
    ));
    full_frame_capabilities(&mut descriptor);
    descriptor
}

/// Descriptor for the display transfer stage.
pub fn display_transform_descriptor() -> NodeDescriptor {
    let mut descriptor = NodeDescriptor::new(DISPLAY_TRANSFORM, "Display Transform");
    // "none" clips at display white (legacy); "filmic" rolls highlights off smoothly.
    descriptor
        .parameters
        .push(ParameterDescriptor::string("tone", "Tone Curve", "none"));
    descriptor.inputs.push(PortDescriptor::input(
        "scene",
        "Scene Linear RGB",
        "color.SceneLinearRGB",
        true,
    ));
    descriptor.outputs.push(PortDescriptor::output(
        "display",
        "Display RGB",
        "color.DisplayRGB",
    ));
    full_frame_capabilities(&mut descriptor);
    descriptor
}

/// RAW Decode node with an injected decoder boundary.
pub struct RawDecode {
    decoder: Arc<dyn RawDecoder>,
}

impl RawDecode {
    pub fn new(decoder: Arc<dyn RawDecoder>) -> Self {
        Self { decoder }
    }
}

impl NodeInstance for RawDecode {
    fn evaluate(
        &self,
        inputs: &Inputs,
        _parameters: &Parameters,
        context: &EvaluationContext,
    ) -> Result<NodeResult, NodeError> {
        context.check_cancelled()?;
        let frame = match inputs.get("bytes") {
            Some(Value::Bytes(bytes)) => self.decoder.decode(bytes).map_err(raw_error)?,
            Some(_) => return Err(NodeError::InvalidParameter("bytes".to_owned())),
            None => {
                if let Some(bytes) = context.source_bytes.as_deref() {
                    self.decoder.decode(bytes).map_err(raw_error)?
                } else if let Some(path) = context.source_path.as_deref() {
                    self.decoder.decode_file(path).map_err(raw_error)?
                } else {
                    return Err(NodeError::MissingInput("bytes".to_owned()));
                }
            }
        };
        context.check_cancelled()?;
        let lens_profile = frame.lens_profile().cloned().unwrap_or_else(|| {
            LensProfile::identity(
                frame
                    .camera()
                    .lens
                    .clone()
                    .unwrap_or_else(|| "Unknown lens".to_owned()),
            )
        });
        let outputs = [
            ("frame".to_owned(), Value::RawFrame(frame.clone())),
            ("mosaic".to_owned(), Value::Mosaic(frame.mosaic().clone())),
            (
                "camera".to_owned(),
                Value::CameraMetadata(frame.camera().clone()),
            ),
            (
                "camera_profile".to_owned(),
                Value::CameraProfile(frame.profile().clone()),
            ),
            ("lens_profile".to_owned(), Value::LensProfile(lens_profile)),
            ("exif".to_owned(), Value::ExifMetadata(frame.exif().clone())),
            (
                "preview".to_owned(),
                Value::EmbeddedPreview(frame.embedded_preview().clone()),
            ),
        ]
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>();
        Ok(NodeResult::new(outputs))
    }
}

struct BlackLevel;

impl NodeInstance for BlackLevel {
    fn evaluate(
        &self,
        inputs: &Inputs,
        _parameters: &Parameters,
        context: &EvaluationContext,
    ) -> Result<NodeResult, NodeError> {
        let frame = raw_frame_input(inputs, "frame")?;
        validate_rgb_cfa(frame.mosaic())?;
        let mosaic = frame
            .mosaic()
            .map_samples_with_cancellation(
                |_, sample, color| {
                    let channel = cfa_channel(color).expect("validated RGB CFA");
                    let black = frame.black_levels()[channel];
                    let white = frame.white_levels()[channel];
                    let range = white - black;
                    if range > 0.0 {
                        (sample - black) / range
                    } else {
                        0.0
                    }
                },
                || context.is_cancelled(),
            )
            .and_then(|mosaic| mosaic.with_clip_levels(Some([1.0; 3])))
            .map_err(raw_error)?;
        Ok(NodeResult::single("mosaic", Value::Mosaic(mosaic)))
    }
}

struct WhiteBalance;

impl NodeInstance for WhiteBalance {
    fn evaluate(
        &self,
        inputs: &Inputs,
        parameters: &Parameters,
        context: &EvaluationContext,
    ) -> Result<NodeResult, NodeError> {
        let mosaic = mosaic_input(inputs, "mosaic")?;
        validate_rgb_cfa(&mosaic)?;
        let as_shot = match inputs.get("frame") {
            None => [1.0; 3],
            Some(Value::RawFrame(frame)) => frame.as_shot_white_balance().unwrap_or([1.0; 3]),
            Some(_) => return Err(NodeError::InvalidParameter("frame".to_owned())),
        };
        // Relative shifts in stops, not Kelvin: warm raises red/lowers blue, +tint is magenta.
        let temperature = float_parameter(parameters, "temperature", 0.0)?;
        let tint = float_parameter(parameters, "tint", 0.0)?;
        if !(-2.0..=2.0).contains(&temperature) || !(-2.0..=2.0).contains(&tint) {
            return Err(NodeError::InvalidParameter(
                "white balance shift".to_owned(),
            ));
        }
        let gains = [
            as_shot[0]
                * parameter_alias(parameters, "red_gain", &["red"], 1.0)?
                * temperature.exp2(),
            as_shot[1]
                * parameter_alias(parameters, "green_gain", &["green"], 1.0)?
                * (-tint).exp2(),
            as_shot[2]
                * parameter_alias(parameters, "blue_gain", &["blue"], 1.0)?
                * (-temperature).exp2(),
        ];
        let balanced = mosaic
            .map_samples_with_cancellation(
                |_, sample, color| sample * gains[cfa_channel(color).expect("validated RGB CFA")],
                || context.is_cancelled(),
            )
            .and_then(|balanced| {
                let levels = balanced
                    .clip_levels()
                    .map(|levels| [0, 1, 2].map(|channel| levels[channel] * gains[channel]));
                balanced.with_clip_levels(levels)
            })
            .map_err(raw_error)?;
        Ok(NodeResult::single("mosaic", Value::Mosaic(balanced)))
    }
}

struct HighlightReconstruction;

impl NodeInstance for HighlightReconstruction {
    fn evaluate(
        &self,
        inputs: &Inputs,
        parameters: &Parameters,
        context: &EvaluationContext,
    ) -> Result<NodeResult, NodeError> {
        let mosaic = mosaic_input(inputs, "mosaic")?;
        let threshold = float_parameter(parameters, "threshold", 1.0)?;
        let strength = float_parameter(parameters, "strength", 1.0)?;
        if threshold < 0.0 || !(0.0..=1.0).contains(&strength) {
            return Err(NodeError::InvalidParameter(
                "highlight reconstruction".to_owned(),
            ));
        }
        match string_parameter(parameters, "method", "compress")? {
            "compress" => {}
            "reconstruct" => {
                let recovered = reconstruct_highlights(&mosaic, threshold, strength, context)?;
                return Ok(NodeResult::single("mosaic", Value::Mosaic(recovered)));
            }
            _ => return Err(NodeError::InvalidParameter("method".to_owned())),
        }
        let recovered = mosaic
            .map_samples_with_cancellation(
                |_, sample, _| {
                    if sample > threshold {
                        threshold + (sample - threshold) * strength
                    } else {
                        sample
                    }
                },
                || context.is_cancelled(),
            )
            .map_err(raw_error)?;
        Ok(NodeResult::single("mosaic", Value::Mosaic(recovered)))
    }
}

struct Demosaic;

impl NodeInstance for Demosaic {
    fn evaluate(
        &self,
        inputs: &Inputs,
        parameters: &Parameters,
        context: &EvaluationContext,
    ) -> Result<NodeResult, NodeError> {
        let mosaic = mosaic_input(inputs, "mosaic")?;
        let malvar = match string_parameter(parameters, "algorithm", "bilinear")? {
            "bilinear" => false,
            "malvar" => true,
            _ => return Err(NodeError::InvalidParameter("algorithm".to_owned())),
        };
        validate_rgb_cfa(&mosaic)?;
        let full_dimensions = mosaic.dimensions();
        let mip = if context.quality() == rawweave_rendering::PreviewQuality::Final {
            0
        } else {
            context.mip_level()
        };
        let sampling = (mip > 0).then_some(PreviewSampling {
            full_dimensions,
            mip,
        });
        let dimensions = match sampling {
            Some(sampling) => sampling
                .dimensions()
                .map_err(|error| NodeError::Message(error.to_string()))?,
            None => full_dimensions,
        };
        let scale = 1_u32 << mip;
        let mut pixels = Vec::with_capacity(
            dimensions
                .pixel_count()
                .map_err(|_| NodeError::Message("demosaic dimensions overflow".to_owned()))?,
        );
        let bayer = bayer_channels(&mosaic);
        for row in 0..dimensions.height {
            context.check_cancelled()?;
            for column in 0..dimensions.width {
                let x = column * scale;
                let y = row * scale;
                let pixel = bayer.and_then(|channels| {
                    malvar
                        .then(|| malvar_demosaic_pixel(&mosaic, channels, x, y))
                        .flatten()
                        .or_else(|| bayer_demosaic_pixel(&mosaic, channels, x, y))
                });
                pixels.push(match pixel {
                    Some(pixel) => pixel,
                    None => demosaic_pixel(&mosaic, x, y)?,
                });
            }
        }
        let scene = SceneLinearRGB::new(dimensions, pixels, WorkingSpace::CameraNative)
            .and_then(|scene| scene.with_sampling(sampling))
            .map_err(|error| NodeError::Message(error.to_string()))?;
        Ok(NodeResult::single("scene", Value::SceneLinearRGB(scene)))
    }
}

struct CameraTransform;

impl NodeInstance for CameraTransform {
    fn evaluate(
        &self,
        inputs: &Inputs,
        parameters: &Parameters,
        context: &EvaluationContext,
    ) -> Result<NodeResult, NodeError> {
        let scene = scene_input(inputs, "scene")?;
        let working_space = working_space_parameter(parameters)?;
        let profile = match inputs.get("camera_profile") {
            None => None,
            Some(Value::CameraProfile(profile)) => Some(profile),
            Some(_) => return Err(NodeError::InvalidParameter("camera_profile".to_owned())),
        };
        let transformed = match profile {
            Some(profile) => {
                if profile.xyz_to_camera[3].iter().any(|value| *value != 0.0) {
                    return Err(NodeError::Message(
                        "unsupported camera profile: fourth channel is not supported".to_owned(),
                    ));
                }
                if profile.is_identity() {
                    scene.with_working_space(working_space)
                } else {
                    let matrix = if bool_parameter(parameters, "white_balanced", false)? {
                        balanced_camera_to_xyz(profile)?
                    } else {
                        profile.camera_to_xyz
                    };
                    let mut xyz_pixels = Vec::with_capacity(scene.pixels().len());
                    for chunk in scene.pixels().chunks(4096) {
                        context.check_cancelled()?;
                        xyz_pixels.extend(chunk.iter().map(|pixel| {
                            [
                                dot(matrix[0], *pixel),
                                dot(matrix[1], *pixel),
                                dot(matrix[2], *pixel),
                            ]
                        }));
                    }
                    MatrixWorkingSpaceTransform::new(working_space)
                        .transform_xyz(scene.dimensions(), xyz_pixels)
                        .and_then(|converted| converted.with_sampling(scene.sampling()))
                        .map_err(|error| NodeError::Message(error.to_string()))?
                }
            }
            None => scene.with_working_space(working_space),
        };
        Ok(NodeResult::single(
            "scene",
            Value::SceneLinearRGB(transformed),
        ))
    }
}

struct LensCorrection;

impl NodeInstance for LensCorrection {
    fn evaluate(
        &self,
        inputs: &Inputs,
        _parameters: &Parameters,
        context: &EvaluationContext,
    ) -> Result<NodeResult, NodeError> {
        let scene = scene_input(inputs, "scene")?;
        let profile = match inputs.get("lens_profile") {
            None => return Ok(NodeResult::single("scene", Value::SceneLinearRGB(scene))),
            Some(Value::LensProfile(profile)) => profile,
            Some(_) => return Err(NodeError::InvalidParameter("lens_profile".to_owned())),
        };
        if profile.is_identity() {
            return Ok(NodeResult::single("scene", Value::SceneLinearRGB(scene)));
        }

        let dimensions = scene.dimensions();
        let width = dimensions.width;
        let height = dimensions.height;
        let source = &scene;
        let reference = scene
            .sampling()
            .map_or(dimensions, |sampling| sampling.full_dimensions);
        let stride = scene.sampling().map_or(1, |sampling| 1_u32 << sampling.mip);
        let scale = stride as f32;
        let mut pixels = Vec::with_capacity(scene.pixels().len());
        for y in 0..height {
            context.check_cancelled()?;
            pixels.extend((0..width).map(|x| {
                    let nx = normalized_coordinate(x * stride, reference.width);
                    let ny = normalized_coordinate(y * stride, reference.height);
                    let radius_squared = nx * nx + ny * ny;
                    let radial = 1.0
                        + profile.radial_distortion[0] * radius_squared
                        + profile.radial_distortion[1] * radius_squared.powi(2)
                        + profile.radial_distortion[2] * radius_squared.powi(3);
                    let tangential_x = 2.0 * profile.tangential_distortion[0] * nx * ny
                        + profile.tangential_distortion[1] * (radius_squared + 2.0 * nx * nx);
                    let tangential_y = profile.tangential_distortion[0]
                        * (radius_squared + 2.0 * ny * ny)
                        + 2.0 * profile.tangential_distortion[1] * nx * ny;
                    let source_x = denormalize_coordinate(
                        (nx * radial + tangential_x).clamp(-1.0, 1.0),
                        reference.width,
                    ) / scale;
                    let source_y = denormalize_coordinate(
                        (ny * radial + tangential_y).clamp(-1.0, 1.0),
                        reference.height,
                    ) / scale;
                    let mut pixel = bilinear_sample(source, source_x, source_y);
                    let vignette = 1.0
                        + profile.vignette[0] * radius_squared
                        + profile.vignette[1] * radius_squared.powi(2)
                        + profile.vignette[2] * radius_squared.powi(3);
                    pixel.iter_mut().for_each(|channel| *channel *= vignette);
                    pixel
                }));
        }
        let corrected = SceneLinearRGB::new(dimensions, pixels, scene.working_space())
            .and_then(|corrected| corrected.with_sampling(scene.sampling()))
            .map_err(|error| NodeError::Message(error.to_string()))?;
        Ok(NodeResult::single(
            "scene",
            Value::SceneLinearRGB(corrected),
        ))
    }
}

struct DisplayTransform;

impl NodeInstance for DisplayTransform {
    fn evaluate(
        &self,
        inputs: &Inputs,
        parameters: &Parameters,
        context: &EvaluationContext,
    ) -> Result<NodeResult, NodeError> {
        let scene = scene_input(inputs, "scene")?;
        let scene = match string_parameter(parameters, "tone", "none")? {
            "none" => scene,
            "filmic" => {
                let mut pixels = Vec::with_capacity(scene.pixels().len());
                for chunk in scene.pixels().chunks(4096) {
                    context.check_cancelled()?;
                    pixels.extend(chunk.iter().map(|pixel| pixel.map(filmic_display_tone)));
                }
                SceneLinearRGB::new(scene.dimensions(), pixels, scene.working_space())
                    .and_then(|toned| toned.with_sampling(scene.sampling()))
                    .map_err(|error| NodeError::Message(error.to_string()))?
            }
            _ => return Err(NodeError::InvalidParameter("tone".to_owned())),
        };
        context.check_cancelled()?;
        let display = SrgbDisplayTransform
            .transform_with_cancellation(&scene, || context.is_cancelled())
            .map_err(|error| NodeError::Message(error.to_string()))?;
        Ok(NodeResult::single("display", Value::DisplayRGB(display)))
    }
}

fn required_input<'a>(inputs: &'a Inputs, port: &str) -> Result<&'a Value, NodeError> {
    inputs
        .get(port)
        .ok_or_else(|| NodeError::MissingInput(port.to_owned()))
}

fn raw_frame_input(inputs: &Inputs, port: &str) -> Result<RawFrame, NodeError> {
    match required_input(inputs, port)? {
        Value::RawFrame(frame) => Ok(frame.clone()),
        _ => Err(NodeError::InvalidParameter(port.to_owned())),
    }
}

fn mosaic_input(inputs: &Inputs, port: &str) -> Result<Mosaic, NodeError> {
    match required_input(inputs, port)? {
        Value::Mosaic(mosaic) => Ok(mosaic.clone()),
        _ => Err(NodeError::InvalidParameter(port.to_owned())),
    }
}

fn scene_input(inputs: &Inputs, port: &str) -> Result<SceneLinearRGB, NodeError> {
    match required_input(inputs, port)? {
        Value::SceneLinearRGB(scene) => Ok(scene.clone()),
        _ => Err(NodeError::InvalidParameter(port.to_owned())),
    }
}

/// Camera-to-XYZ for white-balanced samples: a balanced neutral `(1, 1, 1)` maps to
/// D65 white, so the matrix is scaled by the camera's own response to D65.
fn balanced_camera_to_xyz(
    profile: &rawweave_raw::CameraProfile,
) -> Result<[[f32; 3]; 3], NodeError> {
    const D65: [f32; 3] = [0.950_47, 1.0, 1.088_83];
    let response = [0, 1, 2].map(|row| dot(profile.xyz_to_camera[row], D65));
    if response
        .iter()
        .any(|value| !value.is_finite() || *value <= 0.0)
    {
        return Err(NodeError::Message(
            "camera profile has no positive D65 response to balance against".to_owned(),
        ));
    }
    let neutral = response.map(|value| value / response[1]);
    Ok(profile.camera_to_xyz.map(|row| {
        [
            row[0] * neutral[0],
            row[1] * neutral[1],
            row[2] * neutral[2],
        ]
    }))
}

fn string_parameter<'a>(
    parameters: &'a Parameters,
    id: &str,
    default: &'a str,
) -> Result<&'a str, NodeError> {
    match parameters.get(id) {
        None => Ok(default),
        Some(ParameterValue::String(value)) => Ok(value),
        Some(_) => Err(NodeError::InvalidParameter(id.to_owned())),
    }
}

/// Rebuild clipped sites from unclipped neighbors of the other channels.
///
/// A site at or above `threshold` x its channel's clip level is raised to the mean of
/// the unclipped other-channel samples in its 5x5 neighborhood (white-balanced data is
/// near-neutral in highlights), or to the highest neighboring value when every
/// neighbor is clipped, so fully clipped areas become white rather than magenta.
/// Values are never lowered or clamped.
fn reconstruct_highlights(
    mosaic: &Mosaic,
    threshold: f32,
    strength: f32,
    context: &EvaluationContext,
) -> Result<Mosaic, NodeError> {
    validate_rgb_cfa(mosaic)?;
    let levels = mosaic.clip_levels().ok_or_else(|| {
        NodeError::Message(
            "highlight reconstruction needs clip levels: connect it after Black Level".to_owned(),
        )
    })?;
    let clip = levels.map(|level| level * threshold);
    let dimensions = mosaic.dimensions();
    let (width, height) = (dimensions.width, dimensions.height);
    let channel_at = |x: u32, y: u32| {
        mosaic
            .cfa()
            .color_at(x, y)
            .and_then(cfa_channel)
            .ok_or_else(|| NodeError::Message("unsupported CFA color".to_owned()))
    };
    let samples = mosaic.samples();
    let mut rebuilt = Vec::with_capacity(samples.len());
    for y in 0..height {
        context.check_cancelled()?;
        for x in 0..width {
            let index = y as usize * width as usize + x as usize;
            let own = channel_at(x, y)?;
            let value = samples[index];
            if value < clip[own] {
                rebuilt.push(value);
                continue;
            }
            let (mut sums, mut counts, mut brightest) = ([0.0_f32; 3], [0_u32; 3], value);
            for ny in y.saturating_sub(2)..=(y + 2).min(height - 1) {
                for nx in x.saturating_sub(2)..=(x + 2).min(width - 1) {
                    let channel = channel_at(nx, ny)?;
                    let neighbor = samples[ny as usize * width as usize + nx as usize];
                    brightest = brightest.max(neighbor);
                    if channel != own && neighbor < clip[channel] {
                        sums[channel] += neighbor;
                        counts[channel] += 1;
                    }
                }
            }
            let mut sum = 0.0;
            let mut count = 0_u32;
            for (sum_channel, count_channel) in sums.into_iter().zip(counts) {
                if count_channel > 0 {
                    sum += sum_channel / count_channel as f32;
                    count += 1;
                }
            }
            let estimate = if count == 0 { brightest } else { sum / count as f32 };
            rebuilt.push(value + (estimate.max(value) - value) * strength);
        }
    }
    mosaic.with_samples(rebuilt).map_err(raw_error)
}

fn bool_parameter(parameters: &Parameters, id: &str, default: bool) -> Result<bool, NodeError> {
    match parameters.get(id) {
        None => Ok(default),
        Some(ParameterValue::Boolean(value)) => Ok(*value),
        Some(_) => Err(NodeError::InvalidParameter(id.to_owned())),
    }
}

fn dot(matrix_row: [f32; 3], pixel: [f32; 3]) -> f32 {
    matrix_row[0] * pixel[0] + matrix_row[1] * pixel[1] + matrix_row[2] * pixel[2]
}

fn working_space_parameter(parameters: &Parameters) -> Result<WorkingSpace, NodeError> {
    let Some(value) = parameters.get("working_space") else {
        return Ok(WorkingSpace::Srgb);
    };
    let ParameterValue::String(value) = value else {
        return Err(NodeError::InvalidParameter("working_space".to_owned()));
    };
    match value.as_str() {
        "sRGB" | "sRGB-linear" | "Srgb" => Ok(WorkingSpace::Srgb),
        "CameraNative" | "camera-native" => Ok(WorkingSpace::CameraNative),
        "DisplayP3" | "display-p3" => Ok(WorkingSpace::DisplayP3),
        "ProPhoto" | "prophoto" => Ok(WorkingSpace::ProPhoto),
        "Rec2020" | "rec2020" => Ok(WorkingSpace::Rec2020),
        value if value.starts_with("custom:") => Ok(WorkingSpace::Custom(value[7..].to_owned())),
        _ => Err(NodeError::InvalidParameter("working_space".to_owned())),
    }
}

fn normalized_coordinate(index: u32, size: u32) -> f32 {
    if size <= 1 {
        0.0
    } else {
        (index as f32 / (size - 1) as f32) * 2.0 - 1.0
    }
}

fn denormalize_coordinate(value: f32, size: u32) -> f32 {
    if size <= 1 {
        0.0
    } else {
        (value + 1.0) * (size - 1) as f32 * 0.5
    }
}

fn bilinear_sample(scene: &SceneLinearRGB, x: f32, y: f32) -> [f32; 3] {
    let max_x = scene.dimensions().width.saturating_sub(1) as f32;
    let max_y = scene.dimensions().height.saturating_sub(1) as f32;
    let x = x.clamp(0.0, max_x);
    let y = y.clamp(0.0, max_y);
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let x1 = x0
        .saturating_add(1)
        .min(scene.dimensions().width.saturating_sub(1));
    let y1 = y0
        .saturating_add(1)
        .min(scene.dimensions().height.saturating_sub(1));
    let tx = x - x0 as f32;
    let ty = y - y0 as f32;
    let p00 = scene.pixel(x0, y0).unwrap_or([0.0; 3]);
    let p10 = scene.pixel(x1, y0).unwrap_or(p00);
    let p01 = scene.pixel(x0, y1).unwrap_or(p00);
    let p11 = scene.pixel(x1, y1).unwrap_or(p01);
    std::array::from_fn(|channel| {
        let top = p00[channel] + (p10[channel] - p00[channel]) * tx;
        let bottom = p01[channel] + (p11[channel] - p01[channel]) * tx;
        top + (bottom - top) * ty
    })
}

fn validate_rgb_cfa(mosaic: &Mosaic) -> Result<(), NodeError> {
    if mosaic
        .cfa()
        .colors()
        .iter()
        .any(|color| matches!(color, CfaColor::Extra | CfaColor::Unknown))
    {
        return Err(NodeError::Message(
            "unsupported CFA: RGB nodes do not accept extra or unknown channels".to_owned(),
        ));
    }
    for wanted in [CfaColor::Red, CfaColor::Green, CfaColor::Blue] {
        if !mosaic.cfa().colors().contains(&wanted) {
            return Err(NodeError::Message(format!(
                "unsupported CFA: missing {wanted:?} channel"
            )));
        }
    }
    Ok(())
}

fn cfa_channel(color: CfaColor) -> Option<usize> {
    match color {
        CfaColor::Red => Some(0),
        CfaColor::Green => Some(1),
        CfaColor::Blue => Some(2),
        CfaColor::Extra | CfaColor::Unknown => None,
    }
}

// Only recognize the four ordinary Bayer layouts; other CFAs retain the general search.
fn bayer_channels(mosaic: &Mosaic) -> Option<[usize; 4]> {
    if mosaic.cfa().width() != 2 || mosaic.cfa().height() != 2 {
        return None;
    }
    let colors = mosaic.cfa().colors();
    let channels = [
        cfa_channel(*colors.first()?)?,
        cfa_channel(*colors.get(1)?)?,
        cfa_channel(*colors.get(2)?)?,
        cfa_channel(*colors.get(3)?)?,
    ];
    match channels {
        [0, 1, 1, 2] | [2, 1, 1, 0] | [1, 0, 2, 1] | [1, 2, 0, 1] => Some(channels),
        _ => None,
    }
}

// Interior Bayer interpolation has fixed neighbors. Keep the reference's
// row-major summation order (including its initial +0) for bitwise equality.
/// Malvar-He-Cutler gradient-corrected linear demosaic for one interior Bayer site.
/// Returns `None` within two pixels of the border, where the caller uses bilinear.
fn malvar_demosaic_pixel(
    mosaic: &Mosaic,
    channels: [usize; 4],
    x: u32,
    y: u32,
) -> Option<[f32; 3]> {
    let dimensions = mosaic.dimensions();
    if x < 2 || y < 2 || x + 2 >= dimensions.width || y + 2 >= dimensions.height {
        return None;
    }
    // Five 5-wide row windows centered on (x, y); bounds were checked above.
    let width = usize::try_from(dimensions.width).ok()?;
    let column = usize::try_from(x).ok()?;
    let row = |dy: usize| {
        let start = (usize::try_from(y).ok()? + dy - 2)
            .checked_mul(width)?
            .checked_add(column - 2)?;
        mosaic.samples().get(start..start + 5)
    };
    let (top2, top1, middle, bottom1, bottom2) = (row(0)?, row(1)?, row(2)?, row(3)?, row(4)?);
    let center = middle[2];
    let axis1 = [top1[2], bottom1[2], middle[1], middle[3]];
    let axis2 = [top2[2], bottom2[2], middle[0], middle[4]];
    let diagonal = top1[1] + top1[3] + bottom1[1] + bottom1[3];
    let phase = usize::try_from((y % 2) * 2 + x % 2).ok()?;
    let own = channels[phase];
    let mut pixel = [0.0; 3];
    pixel[own] = center;
    if own == 1 {
        // Green site: one chroma channel is horizontal, the other vertical.
        let horizontal =
            (5.0 * center + 4.0 * (axis1[2] + axis1[3]) - diagonal - (axis2[2] + axis2[3])
                + 0.5 * (axis2[0] + axis2[1]))
                / 8.0;
        let vertical =
            (5.0 * center + 4.0 * (axis1[0] + axis1[1]) - diagonal - (axis2[0] + axis2[1])
                + 0.5 * (axis2[2] + axis2[3]))
                / 8.0;
        pixel[channels[phase ^ 1]] = horizontal;
        pixel[channels[phase ^ 2]] = vertical;
    } else {
        let ring = axis2.iter().sum::<f32>();
        pixel[1] = (4.0 * center + 2.0 * axis1.iter().sum::<f32>() - ring) / 8.0;
        pixel[channels[phase ^ 3]] = (6.0 * center + 2.0 * diagonal - 1.5 * ring) / 8.0;
    }
    Some(pixel)
}

fn bayer_demosaic_pixel(mosaic: &Mosaic, channels: [usize; 4], x: u32, y: u32) -> Option<[f32; 3]> {
    let dimensions = mosaic.dimensions();
    if x == 0
        || y == 0
        || x >= dimensions.width.saturating_sub(1)
        || y >= dimensions.height.saturating_sub(1)
    {
        return None;
    }
    let width = usize::try_from(dimensions.width).ok()?;
    let index = usize::try_from(y)
        .ok()?
        .checked_mul(width)?
        .checked_add(usize::try_from(x).ok()?)?;
    let top = mosaic.samples().get(index - width - 1..index - width + 2)?;
    let middle = mosaic.samples().get(index - 1..index + 2)?;
    let bottom = mosaic.samples().get(index + width - 1..index + width + 2)?;
    let phase = usize::try_from((y % 2) * 2 + x % 2).ok()?;
    let own = channels[phase];
    let mut pixel = [0.0; 3];
    pixel[own] = middle[1];
    if own == 1 {
        pixel[channels[phase ^ 1]] = (0.0 + middle[0] + middle[2]) / 2.0;
        pixel[channels[phase ^ 2]] = (0.0 + top[1] + bottom[1]) / 2.0;
    } else {
        pixel[1] = (0.0 + top[1] + middle[0] + middle[2] + bottom[1]) / 4.0;
        pixel[channels[phase ^ 3]] = (0.0 + top[0] + top[2] + bottom[0] + bottom[2]) / 4.0;
    }
    Some(pixel)
}

/// Search each ring once for all missing channels, retaining the reference
/// sample order and first-available-ring rule for Bayer and X-Trans borders.
fn demosaic_pixel(mosaic: &Mosaic, x: u32, y: u32) -> Result<[f32; 3], NodeError> {
    let own_channel = mosaic
        .cfa()
        .color_at(x, y)
        .and_then(cfa_channel)
        .ok_or_else(|| NodeError::Message("unsupported CFA channel".to_owned()))?;
    let mut pixels = [0.0; 3];
    let mut ready = [false; 3];
    pixels[own_channel] = mosaic.sample(x, y).ok_or_else(|| {
        NodeError::Message("demosaic sample coordinate is outside the mosaic".to_owned())
    })?;
    ready[own_channel] = true;
    let dimensions = mosaic.dimensions();
    let max_radius = dimensions
        .width
        .max(dimensions.height)
        .min(mosaic.cfa().width().max(mosaic.cfa().height()));
    for radius in 1..=max_radius {
        let min_x = x.saturating_sub(radius);
        let max_x = x.saturating_add(radius).min(dimensions.width - 1);
        let min_y = y.saturating_sub(radius);
        let max_y = y.saturating_add(radius).min(dimensions.height - 1);
        let mut totals = [0.0; 3];
        let mut counts = [0_u32; 3];
        for sample_y in min_y..=max_y {
            for sample_x in min_x..=max_x {
                let on_ring = sample_x == min_x
                    || sample_x == max_x
                    || sample_y == min_y
                    || sample_y == max_y;
                if on_ring
                    && let Some(channel) = mosaic
                        .cfa()
                        .color_at(sample_x, sample_y)
                        .and_then(cfa_channel)
                    && !ready[channel]
                    && let Some(sample) = mosaic.sample(sample_x, sample_y)
                {
                    totals[channel] += sample;
                    counts[channel] += 1;
                }
            }
        }
        for channel in 0..3 {
            if counts[channel] > 0 {
                pixels[channel] = totals[channel] / counts[channel] as f32;
                ready[channel] = true;
            }
        }
        if ready.iter().all(|ready| *ready) {
            return Ok(pixels);
        }
    }
    let missing = ready.iter().position(|ready| !ready).unwrap_or(0);
    let color = [CfaColor::Red, CfaColor::Green, CfaColor::Blue]
        .get(missing)
        .copied()
        .unwrap_or(CfaColor::Unknown);
    Err(NodeError::Message(format!(
        "unsupported CFA: no {color:?} sample is available for demosaic"
    )))
}

#[cfg(test)]
fn demosaic_channel(mosaic: &Mosaic, x: u32, y: u32, wanted: CfaColor) -> Result<f32, NodeError> {
    if mosaic.cfa().color_at(x, y) == Some(wanted) {
        return mosaic.sample(x, y).ok_or_else(|| {
            NodeError::Message("demosaic sample coordinate is outside the mosaic".to_owned())
        });
    }

    let dimensions = mosaic.dimensions();
    let max_radius = dimensions.width.max(dimensions.height);
    for radius in 1..=max_radius {
        let min_x = x.saturating_sub(radius);
        let max_x = x.saturating_add(radius).min(dimensions.width - 1);
        let min_y = y.saturating_sub(radius);
        let max_y = y.saturating_add(radius).min(dimensions.height - 1);
        let mut total = 0.0;
        let mut count = 0_u32;
        for sample_y in min_y..=max_y {
            for sample_x in min_x..=max_x {
                let on_ring = sample_x == min_x
                    || sample_x == max_x
                    || sample_y == min_y
                    || sample_y == max_y;
                if on_ring
                    && mosaic.cfa().color_at(sample_x, sample_y) == Some(wanted)
                    && let Some(sample) = mosaic.sample(sample_x, sample_y)
                {
                    total += sample;
                    count += 1;
                }
            }
        }
        if count > 0 {
            return Ok(total / count as f32);
        }
    }
    Err(NodeError::Message(format!(
        "unsupported CFA: no {wanted:?} sample is available for demosaic"
    )))
}

fn float_parameter(parameters: &Parameters, id: &str, default: f32) -> Result<f32, NodeError> {
    match parameters.get(id) {
        None => Ok(default),
        Some(ParameterValue::Float(value)) if value.is_finite() => Ok(*value),
        Some(_) => Err(NodeError::InvalidParameter(id.to_owned())),
    }
}

fn parameter_alias(
    parameters: &Parameters,
    id: &str,
    aliases: &[&str],
    default: f32,
) -> Result<f32, NodeError> {
    if parameters.contains_key(id) {
        return float_parameter(parameters, id, default);
    }
    for alias in aliases {
        if parameters.contains_key(*alias) {
            return float_parameter(parameters, alias, default);
        }
    }
    Ok(default)
}

fn raw_error(error: RawError) -> NodeError {
    NodeError::Message(error.to_string())
}

fn black_level_factory() -> Box<dyn NodeInstance> {
    Box::new(BlackLevel)
}

fn white_balance_factory() -> Box<dyn NodeInstance> {
    Box::new(WhiteBalance)
}

fn highlight_reconstruction_factory() -> Box<dyn NodeInstance> {
    Box::new(HighlightReconstruction)
}

fn demosaic_factory() -> Box<dyn NodeInstance> {
    Box::new(Demosaic)
}

fn camera_transform_factory() -> Box<dyn NodeInstance> {
    Box::new(CameraTransform)
}

fn lens_correction_factory() -> Box<dyn NodeInstance> {
    Box::new(LensCorrection)
}

fn display_transform_factory() -> Box<dyn NodeInstance> {
    Box::new(DisplayTransform)
}

/// Register RAW nodes using an explicitly selected decoder.
pub fn register_nodes_with_decoder(
    registry: &mut NodeRegistry,
    decoder: Arc<dyn RawDecoder>,
) -> Result<(), rawweave_node_api::RegistryError> {
    let decode_decoder = Arc::clone(&decoder);
    registry.register_factory(raw_decode_descriptor(), move || {
        Box::new(RawDecode::new(Arc::clone(&decode_decoder)))
    })?;
    registry.register(black_level_descriptor(), black_level_factory)?;
    registry.register(white_balance_descriptor(), white_balance_factory)?;
    registry.register(
        highlight_reconstruction_descriptor(),
        highlight_reconstruction_factory,
    )?;
    registry.register(demosaic_descriptor(), demosaic_factory)?;
    registry.register(camera_transform_descriptor(), camera_transform_factory)?;
    registry.register(lens_correction_descriptor(), lens_correction_factory)?;
    registry.register(display_transform_descriptor(), display_transform_factory)
}

/// Register RAW nodes with any decoder implementation.
pub fn register_nodes_with_decoder_instance<D: RawDecoder + 'static>(
    registry: &mut NodeRegistry,
    decoder: D,
) -> Result<(), rawweave_node_api::RegistryError> {
    register_nodes_with_decoder(registry, Arc::new(decoder))
}

/// Register RAW nodes with the default FlashRaw sensor decoder.
pub fn register_nodes(registry: &mut NodeRegistry) -> Result<(), rawweave_node_api::RegistryError> {
    register_nodes_with_decoder(registry, Arc::new(FlashRawDecoder::default()))
}

/// Node pack containing the initial RAW pipeline stages.
pub struct RawNodePack {
    decoder: Arc<dyn RawDecoder>,
}

impl Default for RawNodePack {
    fn default() -> Self {
        Self {
            decoder: Arc::new(FlashRawDecoder::default()),
        }
    }
}

impl RawNodePack {
    /// Construct a pack using a decoder implementation, typically a deterministic test decoder.
    pub fn with_decoder<D: RawDecoder + 'static>(decoder: D) -> Self {
        Self {
            decoder: Arc::new(decoder),
        }
    }

    /// Construct a pack from a shared decoder object.
    pub fn with_decoder_arc(decoder: Arc<dyn RawDecoder>) -> Self {
        Self { decoder }
    }
}

impl NodePack for RawNodePack {
    fn id(&self) -> &'static str {
        "raw"
    }

    fn register(
        &self,
        registry: &mut NodeRegistry,
    ) -> Result<(), rawweave_node_api::RegistryError> {
        register_nodes_with_decoder(registry, Arc::clone(&self.decoder))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawweave_raw::{DeterministicCorpus, DeterministicDecoder};

    #[test]
    fn shared_neighbor_search_matches_channel_reference_at_every_border() {
        for frame in [
            DeterministicCorpus::bayer_12_bit(),
            DeterministicCorpus::xtrans_14_bit(),
        ] {
            let varied = frame
                .mosaic()
                .map_samples(|index, _, _| [-0.0, -0.5, 10_000.0, f32::MAX / 8.0, 0.75][index % 5])
                .unwrap();
            for mosaic in [frame.mosaic(), &varied] {
                for y in 0..mosaic.dimensions().height {
                    for x in 0..mosaic.dimensions().width {
                        let expected = [
                            demosaic_channel(mosaic, x, y, CfaColor::Red).unwrap(),
                            demosaic_channel(mosaic, x, y, CfaColor::Green).unwrap(),
                            demosaic_channel(mosaic, x, y, CfaColor::Blue).unwrap(),
                        ];
                        assert_eq!(
                            demosaic_pixel(mosaic, x, y).unwrap().map(f32::to_bits),
                            expected.map(f32::to_bits)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn bayer_fast_path_matches_reference_for_all_phases_and_borders() {
        use rawweave_raw::CfaPattern;
        let frame = DeterministicCorpus::bayer_12_bit();
        for colors in [
            vec![
                CfaColor::Red,
                CfaColor::Green,
                CfaColor::Green,
                CfaColor::Blue,
            ],
            vec![
                CfaColor::Blue,
                CfaColor::Green,
                CfaColor::Green,
                CfaColor::Red,
            ],
            vec![
                CfaColor::Green,
                CfaColor::Red,
                CfaColor::Blue,
                CfaColor::Green,
            ],
            vec![
                CfaColor::Green,
                CfaColor::Blue,
                CfaColor::Red,
                CfaColor::Green,
            ],
        ] {
            let cfa = CfaPattern::new(2, 2, colors).unwrap();
            for (width, height) in [(2, 2), (2, 7), (7, 2), (3, 3), (9, 8)] {
                let mosaic = Mosaic::new(
                    rawweave_image::Dimensions::new(width, height),
                    (0..width * height)
                        .map(|index| {
                            [-0.0, -0.5, 0.75, 10_000.0, f32::MAX / 8.0][index as usize % 5]
                        })
                        .collect(),
                    12,
                    cfa.clone(),
                    frame.mosaic().orientation(),
                )
                .unwrap();
                let channels = bayer_channels(&mosaic).unwrap();
                for y in 0..height {
                    for x in 0..width {
                        let fast = bayer_demosaic_pixel(&mosaic, channels, x, y);
                        assert_eq!(
                            fast.is_some(),
                            x > 0 && y > 0 && x + 1 < width && y + 1 < height
                        );
                        if let Some(fast) = fast {
                            assert_eq!(
                                fast.map(f32::to_bits),
                                demosaic_pixel(&mosaic, x, y).unwrap().map(f32::to_bits)
                            );
                        }
                    }
                }
            }
        }
        assert!(bayer_channels(DeterministicCorpus::xtrans_14_bit().mosaic()).is_none());
        let unusual = Mosaic::new(
            rawweave_image::Dimensions::new(2, 2),
            vec![0.5; 4],
            12,
            CfaPattern::new(
                2,
                2,
                vec![
                    CfaColor::Red,
                    CfaColor::Red,
                    CfaColor::Green,
                    CfaColor::Blue,
                ],
            )
            .unwrap(),
            frame.mosaic().orientation(),
        )
        .unwrap();
        assert!(bayer_channels(&unusual).is_none());
    }

    #[test]
    fn preview_demosaic_computes_only_requested_rgb_samples_and_final_stays_full_size() {
        use rawweave_rendering::PreviewQuality;
        for frame in [
            DeterministicCorpus::bayer_12_bit(),
            DeterministicCorpus::xtrans_14_bit(),
        ] {
            let inputs = [("mosaic".to_owned(), Value::Mosaic(frame.mosaic().clone()))]
                .into_iter()
                .collect();
            let full = Demosaic
                .evaluate(&inputs, &Parameters::new(), &EvaluationContext::default())
                .unwrap();
            let Value::SceneLinearRGB(full) = &full.outputs["scene"] else {
                panic!()
            };
            for mip in [1, 2, 6] {
                let context = EvaluationContext::default().with_mip_level(mip);
                let reduced = Demosaic
                    .evaluate(&inputs, &Parameters::new(), &context)
                    .unwrap();
                let Value::SceneLinearRGB(reduced) = &reduced.outputs["scene"] else {
                    panic!()
                };
                let expected = rawweave_image::Dimensions::new(
                    full.dimensions().width.div_ceil(1 << mip),
                    full.dimensions().height.div_ceil(1 << mip),
                );
                assert_eq!(reduced.dimensions(), expected);
                assert_eq!(reduced.pixels().len(), expected.pixel_count().unwrap());
                for y in 0..expected.height {
                    for x in 0..expected.width {
                        assert_eq!(
                            reduced.pixel(x, y).unwrap().map(f32::to_bits),
                            full.pixel(x << mip, y << mip).unwrap().map(f32::to_bits)
                        );
                    }
                }
                let final_result = Demosaic
                    .evaluate(
                        &inputs,
                        &Parameters::new(),
                        &context.with_quality(PreviewQuality::Final),
                    )
                    .unwrap();
                assert_eq!(
                    final_result.outputs["scene"],
                    Value::SceneLinearRGB(full.clone())
                );
            }
        }
    }

    fn balance(inputs: &Inputs, parameters: &Parameters) -> Mosaic {
        let result = WhiteBalance
            .evaluate(inputs, parameters, &EvaluationContext::default())
            .unwrap();
        let Value::Mosaic(mosaic) = &result.outputs["mosaic"] else {
            panic!()
        };
        mosaic.clone()
    }

    fn gains_of(source: &Mosaic, balanced: &Mosaic) -> [f32; 3] {
        let mut gains = [f32::NAN; 3];
        let width = source.dimensions().width;
        for (index, (before, after)) in source.samples().iter().zip(balanced.samples()).enumerate()
        {
            let color = source
                .cfa()
                .color_at(index as u32 % width, index as u32 / width)
                .unwrap();
            if *before > 0.0 {
                gains[cfa_channel(color).unwrap()] = after / before;
            }
        }
        gains
    }

    fn assert_gains(actual: [f32; 3], expected: [f32; 3]) {
        for (actual, expected) in actual.iter().zip(expected) {
            assert!((actual - expected).abs() < 1e-5, "{actual} != {expected}");
        }
    }

    #[test]
    fn white_balance_uses_as_shot_multipliers_only_when_the_frame_is_connected() {
        let frame = DeterministicCorpus::bayer_12_bit()
            .with_as_shot_white_balance(Some([2.0, 1.0, 1.5]))
            .unwrap();
        let mosaic = frame.mosaic().clone();
        let legacy: Inputs = [("mosaic".to_owned(), Value::Mosaic(mosaic.clone()))]
            .into_iter()
            .collect();
        // Workflows saved before the frame input existed keep unit gains.
        assert_gains(
            gains_of(&mosaic, &balance(&legacy, &Parameters::new())),
            [1.0; 3],
        );
        let mut connected = legacy.clone();
        connected.insert("frame".to_owned(), Value::RawFrame(frame));
        assert_gains(
            gains_of(&mosaic, &balance(&connected, &Parameters::new())),
            [2.0, 1.0, 1.5],
        );
        // Manual gains and the relative temperature/tint sit on top of as-shot.
        let parameters: Parameters = [
            ("red_gain".to_owned(), ParameterValue::Float(1.5)),
            ("temperature".to_owned(), ParameterValue::Float(1.0)),
            ("tint".to_owned(), ParameterValue::Float(1.0)),
        ]
        .into_iter()
        .collect();
        assert_gains(
            gains_of(&mosaic, &balance(&connected, &parameters)),
            [2.0 * 1.5 * 2.0, 0.5, 1.5 / 2.0],
        );
        let invalid: Parameters = [("temperature".to_owned(), ParameterValue::Float(3.0))]
            .into_iter()
            .collect();
        assert!(
            WhiteBalance
                .evaluate(&connected, &invalid, &EvaluationContext::default())
                .is_err()
        );
    }

    #[test]
    fn camera_transform_maps_a_balanced_neutral_to_working_space_white() {
        use rawweave_raw::CameraProfile;
        // A plausible non-identity camera matrix (rows: camera R, G, B from XYZ).
        let xyz_to_camera = [
            [0.71, -0.13, -0.08],
            [-0.42, 1.18, 0.27],
            [-0.06, 0.18, 0.62],
            [0.0; 3],
        ];
        let profile = CameraProfile::from_xyz_to_camera("Test", "Camera", xyz_to_camera).unwrap();
        let run = |pixel: [f32; 3], balanced: bool| {
            let scene = SceneLinearRGB::new(
                rawweave_image::Dimensions::new(1, 1),
                vec![pixel],
                WorkingSpace::CameraNative,
            )
            .unwrap();
            let inputs: Inputs = [
                ("scene".to_owned(), Value::SceneLinearRGB(scene)),
                (
                    "camera_profile".to_owned(),
                    Value::CameraProfile(profile.clone()),
                ),
            ]
            .into_iter()
            .collect();
            let parameters: Parameters = [(
                "white_balanced".to_owned(),
                ParameterValue::Boolean(balanced),
            )]
            .into_iter()
            .collect();
            let result = CameraTransform
                .evaluate(&inputs, &parameters, &EvaluationContext::default())
                .unwrap();
            let Value::SceneLinearRGB(scene) = &result.outputs["scene"] else {
                panic!()
            };
            scene.pixels()[0]
        };
        // A D65 neutral as the sensor records it, and the same neutral after
        // daylight white balance (green kept, red/blue scaled to match green).
        let d65 = [0.950_47, 1.0, 1.088_83];
        let camera = [0, 1, 2].map(|row| dot(xyz_to_camera[row], d65) * 0.4);
        let balanced = run([camera[1]; 3], true);
        let legacy = run(camera, false);
        for channel in 0..3 {
            assert!(
                (balanced[channel] - balanced[1]).abs() < 1e-4,
                "{balanced:?}"
            );
            assert!(
                (balanced[channel] - legacy[channel]).abs() < 1e-4,
                "{balanced:?} {legacy:?}"
            );
        }
        assert!(
            (balanced[1] - 0.4).abs() < 1e-3,
            "white stays at its exposure: {balanced:?}"
        );
        // Without the flag a balanced neutral is double-corrected and tinted.
        let unflagged = run([camera[1]; 3], false);
        assert!((unflagged[0] - unflagged[2]).abs() > 0.05, "{unflagged:?}");
    }

    fn rggb(width: u32, height: u32, samples: Vec<f32>) -> Mosaic {
        let cfa = rawweave_raw::CfaPattern::new(
            2,
            2,
            vec![
                CfaColor::Red,
                CfaColor::Green,
                CfaColor::Green,
                CfaColor::Blue,
            ],
        )
        .unwrap();
        Mosaic::new(
            rawweave_image::Dimensions::new(width, height),
            samples,
            12,
            cfa,
            DeterministicCorpus::bayer_12_bit().mosaic().orientation(),
        )
        .unwrap()
    }

    #[test]
    fn black_level_and_white_balance_track_where_each_channel_clips() {
        let frame = DeterministicCorpus::bayer_12_bit()
            .with_as_shot_white_balance(Some([2.0, 1.0, 1.5]))
            .unwrap();
        let inputs: Inputs = [("frame".to_owned(), Value::RawFrame(frame.clone()))]
            .into_iter()
            .collect();
        let result = BlackLevel
            .evaluate(&inputs, &Parameters::new(), &EvaluationContext::default())
            .unwrap();
        let Value::Mosaic(normalized) = &result.outputs["mosaic"] else {
            panic!()
        };
        assert_eq!(normalized.clip_levels(), Some([1.0; 3]));
        let inputs: Inputs = [
            ("mosaic".to_owned(), Value::Mosaic(normalized.clone())),
            ("frame".to_owned(), Value::RawFrame(frame)),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            balance(&inputs, &Parameters::new()).clip_levels(),
            Some([2.0, 1.0, 1.5])
        );
    }

    fn reconstruct(mosaic: Mosaic, parameters: &[(&str, ParameterValue)]) -> Vec<f32> {
        let inputs: Inputs = [("mosaic".to_owned(), Value::Mosaic(mosaic))]
            .into_iter()
            .collect();
        let parameters: Parameters = parameters
            .iter()
            .map(|(id, value)| ((*id).to_owned(), value.clone()))
            .collect();
        let result = HighlightReconstruction
            .evaluate(&inputs, &parameters, &EvaluationContext::default())
            .unwrap();
        let Value::Mosaic(mosaic) = &result.outputs["mosaic"] else {
            panic!()
        };
        mosaic.samples().to_vec()
    }

    #[test]
    fn highlight_reconstruction_rebuilds_clipped_channels_from_unclipped_ones() {
        // 4x4 RGGB after white balance: red clips at 2.0, green at 1.0, blue at 1.5.
        // Green is clipped everywhere; red/blue still read a near-neutral 1.3/1.2.
        let partly = (0..16)
            .map(|index| match (index / 4 % 2, index % 4 % 2) {
                (0, 0) => 1.3,
                (1, 1) => 1.2,
                _ => 1.0,
            })
            .collect::<Vec<_>>();
        let mosaic = rggb(4, 4, partly.clone())
            .with_clip_levels(Some([2.0, 1.0, 1.5]))
            .unwrap();
        let method = ("method", ParameterValue::String("reconstruct".into()));
        let rebuilt = reconstruct(mosaic.clone(), std::slice::from_ref(&method));
        // Green at (1,1)'s neighbor (1,0): red neighbors 1.3, blue neighbors 1.2.
        assert!((rebuilt[1] - 1.25).abs() < 1e-5, "{rebuilt:?}");
        assert!(rebuilt.iter().all(|value| *value >= 1.0), "never darkens");
        assert_eq!(rebuilt[0], 1.3, "unclipped sites are untouched");
        // Strength blends between the original and the rebuilt value.
        let half = reconstruct(
            mosaic.clone(),
            &[method.clone(), ("strength", ParameterValue::Float(0.5))],
        );
        assert!((half[1] - 1.125).abs() < 1e-5);
        // Everything clipped: channels rise to the highest clip level, i.e. white.
        let full = rggb(
            4,
            4,
            (0..16)
                .map(|index| match (index / 4 % 2, index % 4 % 2) {
                    (0, 0) => 2.0,
                    (1, 1) => 1.5,
                    _ => 1.0,
                })
                .collect(),
        )
        .with_clip_levels(Some([2.0, 1.0, 1.5]))
        .unwrap();
        assert!(
            reconstruct(full, std::slice::from_ref(&method))
                .iter()
                .all(|value| *value == 2.0)
        );
        // The legacy default (compress, threshold 1, strength 1) is unchanged.
        assert_eq!(reconstruct(mosaic.clone(), &[]), partly);
        // Reconstruction needs to know where channels clip.
        let inputs: Inputs = [("mosaic".to_owned(), Value::Mosaic(rggb(4, 4, partly)))]
            .into_iter()
            .collect();
        let parameters: Parameters = [("method".to_owned(), method.1)].into_iter().collect();
        assert!(
            HighlightReconstruction
                .evaluate(&inputs, &parameters, &EvaluationContext::default())
                .is_err()
        );
    }

    #[test]
    fn display_transform_filmic_keeps_mid_grey_and_rolls_off_highlights() {
        let scene = SceneLinearRGB::new(
            rawweave_image::Dimensions::new(3, 1),
            vec![[0.18; 3], [4.0; 3], [0.0; 3]],
            WorkingSpace::Srgb,
        )
        .unwrap();
        let inputs: Inputs = [("scene".to_owned(), Value::SceneLinearRGB(scene))]
            .into_iter()
            .collect();
        let run = |tone: Option<&str>| {
            let parameters: Parameters = tone
                .map(|tone| ("tone".to_owned(), ParameterValue::String(tone.into())))
                .into_iter()
                .collect();
            let result = DisplayTransform
                .evaluate(&inputs, &parameters, &EvaluationContext::default())
                .unwrap();
            let Value::DisplayRGB(display) = &result.outputs["display"] else {
                panic!()
            };
            display.pixels().to_vec()
        };
        let legacy = run(None);
        assert_eq!(run(Some("none")), legacy);
        assert_eq!(legacy[1][0], 1.0, "without a curve, highlights clip");
        let filmic = run(Some("filmic"));
        assert!(
            (filmic[0][0] - legacy[0][0]).abs() < 0.01,
            "mid grey kept: {filmic:?}"
        );
        assert!(
            filmic[1][0] < 0.99,
            "4x mid-white still has headroom: {filmic:?}"
        );
        assert_eq!(filmic[2][0], 0.0);
        let parameters: Parameters = [("tone".to_owned(), ParameterValue::String("x".into()))]
            .into_iter()
            .collect();
        assert!(
            DisplayTransform
                .evaluate(&inputs, &parameters, &EvaluationContext::default())
                .is_err()
        );
    }

    fn demosaic_with(mosaic: &Mosaic, algorithm: Option<&str>, mip: u8) -> SceneLinearRGB {
        let inputs: Inputs = [("mosaic".to_owned(), Value::Mosaic(mosaic.clone()))]
            .into_iter()
            .collect();
        let parameters: Parameters = algorithm
            .map(|name| ("algorithm".to_owned(), ParameterValue::String(name.into())))
            .into_iter()
            .collect();
        let result = Demosaic
            .evaluate(
                &inputs,
                &parameters,
                &EvaluationContext::default().with_mip_level(mip),
            )
            .unwrap();
        let Value::SceneLinearRGB(scene) = &result.outputs["scene"] else {
            panic!()
        };
        scene.clone()
    }

    #[test]
    fn malvar_demosaic_resolves_neutral_detail_better_than_bilinear() {
        // A neutral (R = G = B) scene with fine diagonal detail, sampled through RGGB.
        let (width, height) = (32_u32, 32_u32);
        let truth = |x: u32, y: u32| 0.5 + 0.4 * ((x as f32 * 0.9).sin() * (y as f32 * 0.7).cos());
        let mosaic = rggb(
            width,
            height,
            (0..width * height)
                .map(|index| truth(index % width, index / width))
                .collect(),
        );
        let error = |scene: &SceneLinearRGB| {
            let mut sum = 0.0_f64;
            for y in 2..height - 2 {
                for x in 2..width - 2 {
                    let expected = truth(x, y);
                    for channel in scene.pixel(x, y).unwrap() {
                        sum += f64::from((channel - expected).powi(2));
                    }
                }
            }
            sum
        };
        let bilinear = demosaic_with(&mosaic, None, 0);
        assert_eq!(demosaic_with(&mosaic, Some("bilinear"), 0), bilinear);
        let malvar = demosaic_with(&mosaic, Some("malvar"), 0);
        assert!(
            error(&malvar) < error(&bilinear) * 0.5,
            "malvar {} vs bilinear {}",
            error(&malvar),
            error(&bilinear)
        );
        // Measured sites are kept exactly, and borders fall back to bilinear.
        assert_eq!(malvar.pixel(5, 5).unwrap()[2], mosaic.sample(5, 5).unwrap());
        assert_eq!(malvar.pixel(0, 0), bilinear.pixel(0, 0));
        // Preview mips sample the same full-resolution result.
        let preview = demosaic_with(&mosaic, Some("malvar"), 1);
        assert_eq!(preview.pixel(3, 2), malvar.pixel(6, 4));
        // X-Trans has no Malvar kernel and keeps the generic interpolation.
        let xtrans = DeterministicCorpus::xtrans_14_bit().mosaic().clone();
        assert_eq!(
            demosaic_with(&xtrans, Some("malvar"), 0),
            demosaic_with(&xtrans, None, 0)
        );
        let inputs: Inputs = [("mosaic".to_owned(), Value::Mosaic(mosaic))]
            .into_iter()
            .collect();
        let parameters: Parameters = [(
            "algorithm".to_owned(),
            ParameterValue::String("magic".into()),
        )]
        .into_iter()
        .collect();
        assert!(
            Demosaic
                .evaluate(&inputs, &parameters, &EvaluationContext::default())
                .is_err()
        );
    }

    #[test]
    fn default_descriptors_are_registered() {
        let mut registry = NodeRegistry::default();
        register_nodes_with_decoder_instance(
            &mut registry,
            DeterministicDecoder::new(DeterministicCorpus::bayer_12_bit()),
        )
        .unwrap();
        assert_eq!(registry.descriptors().len(), 8);
        assert_eq!(
            registry.descriptor(DISPLAY_TRANSFORM).unwrap().outputs[0].data_type,
            "color.DisplayRGB"
        );
    }
}
