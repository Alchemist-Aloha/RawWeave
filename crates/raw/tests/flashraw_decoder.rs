use rawweave_image::Dimensions;
use rawweave_raw::{CfaColor, FlashRawDecoder, Orientation, RawDecodeLimits, RawError};

#[test]
fn flashraw_preserves_sensor_samples_calibration_and_orientation() {
    let frame = FlashRawDecoder::default().decode(&dng(false)).unwrap();
    assert_eq!(frame.sensor_dimensions(), Dimensions::new(4, 2));
    assert_eq!(
        frame.mosaic().samples(),
        &[100.0, 200.0, 300.0, 400.0, 500.0, 600.0, 700.0, 65535.0]
    );
    assert_eq!(frame.mosaic().bit_depth(), 16);
    assert_eq!(frame.mosaic().orientation(), Orientation::Rotate90);
    assert_eq!(
        frame.mosaic().cfa().colors(),
        &[
            CfaColor::Green,
            CfaColor::Blue,
            CfaColor::Red,
            CfaColor::Green
        ]
    );
    assert_eq!(frame.black_levels(), &[10.0, 22.0, 30.0, 22.0]);
    assert_eq!(frame.white_levels(), &[65535.0; 4]);
    assert_eq!(frame.camera().make, "Test");
    assert_eq!(frame.camera().model, "Sensor");
}

#[test]
fn flashraw_keeps_float_sensor_values_instead_of_quantizing_or_clamping() {
    let frame = FlashRawDecoder::default().decode(&dng(true)).unwrap();
    assert_eq!(
        frame.mosaic().samples(),
        &[-0.25, 0.125, 0.5, 1.25, 2.0, 3.0, 4.0, 5.0]
    );
}

#[test]
fn flashraw_rejects_non_finite_float_sensor_samples() {
    let mut input = dng(true);
    let last_sample = input.len() - 4;
    input[last_sample..].copy_from_slice(&f32::NAN.to_le_bytes());
    assert_eq!(
        FlashRawDecoder::default().decode(&input).unwrap_err(),
        RawError::NonFiniteSample(7)
    );
}

#[test]
fn flashraw_requires_supplied_camera_calibration() {
    let mut input = dng(false);
    let count = usize::from(u16::from_le_bytes(input[8..10].try_into().unwrap()));
    let entry = input[10..10 + 12 * count]
        .as_chunks_mut::<12>()
        .0
        .iter_mut()
        .find(|entry| u16::from_le_bytes(entry[..2].try_into().unwrap()) == 50721)
        .unwrap();
    entry[..2].copy_from_slice(&65000_u16.to_le_bytes());
    assert!(matches!(
        FlashRawDecoder::default().decode(&input),
        Err(RawError::InvalidCameraMatrix(_))
    ));
}

#[test]
fn flashraw_rejects_truncated_sensor_data_instead_of_zero_filling() {
    let mut input = dng(false);
    input.truncate(input.len() - 2);
    assert!(matches!(
        FlashRawDecoder::default().decode(&input),
        Err(RawError::Decoder(_))
    ));
}

#[test]
fn flashraw_enforces_asymmetric_dimension_pixel_and_sample_limits() {
    for (limits, expected) in [
        (
            RawDecodeLimits {
                max_width: 3,
                ..Default::default()
            },
            RawError::DimensionTooLarge {
                dimensions: Dimensions::new(4, 2),
                max_width: 3,
                max_height: 32768,
            },
        ),
        (
            RawDecodeLimits {
                max_height: 1,
                ..Default::default()
            },
            RawError::DimensionTooLarge {
                dimensions: Dimensions::new(4, 2),
                max_width: 32768,
                max_height: 1,
            },
        ),
        (
            RawDecodeLimits {
                max_pixels: 7,
                ..Default::default()
            },
            RawError::PixelCountTooLarge { actual: 8, max: 7 },
        ),
        (
            RawDecodeLimits {
                max_samples: 7,
                ..Default::default()
            },
            RawError::SampleCountTooLarge { actual: 8, max: 7 },
        ),
    ] {
        assert_eq!(
            FlashRawDecoder::with_limits(limits)
                .decode(&dng(false))
                .unwrap_err(),
            expected
        );
    }
}

// A tiny uncompressed GRBG DNG with a supplied identity calibration, not camera data.
fn dng(float: bool) -> Vec<u8> {
    let samples = if float {
        [-0.25_f32, 0.125, 0.5, 1.25, 2.0, 3.0, 4.0, 5.0]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>()
    } else {
        [100_u16, 200, 300, 400, 500, 600, 700, 65535]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect()
    };
    let matrix = [1_i32, 0, 0, 0, 1, 0, 0, 0, 1]
        .into_iter()
        .flat_map(|n| [n.to_le_bytes(), 1_i32.to_le_bytes()].concat())
        .collect();
    // MapPolynomial would zero the mosaic if vendor development opcodes were enabled.
    let opcodes: Vec<u8> = [
        1_u32,
        8,
        0x0103_0000,
        0,
        44,
        0,
        0,
        2,
        4,
        0,
        1,
        1,
        1,
        0,
        0,
        0,
    ]
    .into_iter()
    .flat_map(u32::to_be_bytes)
    .collect();
    let mut entries: Vec<(u16, u16, u32, Vec<u8>)> = vec![
        (256, 4, 1, 4_u32.to_le_bytes().to_vec()),
        (257, 4, 1, 2_u32.to_le_bytes().to_vec()),
        (
            258,
            3,
            1,
            if float { 32_u16 } else { 16 }.to_le_bytes().to_vec(),
        ),
        (259, 3, 1, 1_u16.to_le_bytes().to_vec()),
        (262, 3, 1, 32803_u16.to_le_bytes().to_vec()),
        (271, 2, 5, b"Test\0".to_vec()),
        (272, 2, 7, b"Sensor\0".to_vec()),
        (273, 4, 1, vec![0; 4]),
        (274, 3, 1, 6_u16.to_le_bytes().to_vec()),
        (277, 3, 1, 1_u16.to_le_bytes().to_vec()),
        (278, 4, 1, 2_u32.to_le_bytes().to_vec()),
        (
            279,
            4,
            1,
            u32::try_from(samples.len()).unwrap().to_le_bytes().to_vec(),
        ),
        (
            339,
            3,
            1,
            if float { 3_u16 } else { 1 }.to_le_bytes().to_vec(),
        ),
        (33421, 3, 2, vec![2, 0, 2, 0]),
        (33422, 1, 4, vec![1, 2, 0, 1]),
        (50706, 1, 4, vec![1, 4, 0, 0]),
        (50710, 1, 3, vec![0, 1, 2]),
        (50713, 3, 2, vec![2, 0, 2, 0]),
        (
            50714,
            3,
            4,
            [20_u16, 30, 10, 24]
                .into_iter()
                .flat_map(u16::to_le_bytes)
                .collect(),
        ),
        (50717, 4, 1, 65535_u32.to_le_bytes().to_vec()),
        (50721, 10, 9, matrix),
        (50778, 3, 1, 21_u16.to_le_bytes().to_vec()),
        (51008, 7, u32::try_from(opcodes.len()).unwrap(), opcodes),
    ];
    entries.sort_by_key(|entry| entry.0);
    let mut bytes = b"II*\0\x08\0\0\0".to_vec();
    bytes.extend_from_slice(&u16::try_from(entries.len()).unwrap().to_le_bytes());
    bytes.resize(8 + 2 + 12 * entries.len() + 4, 0);
    let mut strip_entry = 0;
    for (index, (tag, kind, count, value)) in entries.into_iter().enumerate() {
        let offset = 10 + 12 * index;
        bytes[offset..offset + 2].copy_from_slice(&tag.to_le_bytes());
        bytes[offset + 2..offset + 4].copy_from_slice(&kind.to_le_bytes());
        bytes[offset + 4..offset + 8].copy_from_slice(&count.to_le_bytes());
        if tag == 273 {
            strip_entry = offset + 8;
        }
        if value.len() <= 4 {
            bytes[offset + 8..offset + 8 + value.len()].copy_from_slice(&value);
        } else {
            let pointer = u32::try_from(bytes.len()).unwrap().to_le_bytes();
            bytes[offset + 8..offset + 12].copy_from_slice(&pointer);
            bytes.extend_from_slice(&value);
        }
    }
    let pointer = u32::try_from(bytes.len()).unwrap().to_le_bytes();
    bytes[strip_entry..strip_entry + 4].copy_from_slice(&pointer);
    bytes.extend_from_slice(&samples);
    bytes
}
