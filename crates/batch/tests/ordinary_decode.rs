use rawweave_batch::{
    MAX_ORDINARY_ENCODED_BYTES, MAX_ORDINARY_IMAGE_EDGE, MAX_ORDINARY_IMAGE_PIXELS,
    OrdinaryDecodeError, decode_ordinary_bytes, validate_dimensions,
};
use std::io::Cursor;

fn declared_png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(Cursor::new(&mut bytes), 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[0, 0, 0, 255]).unwrap();
        writer.finish().unwrap();
    }
    bytes[16..20].copy_from_slice(&width.to_be_bytes());
    bytes[20..24].copy_from_slice(&height.to_be_bytes());
    let crc = png_crc32(&bytes[12..29]);
    bytes[29..33].copy_from_slice(&crc.to_be_bytes());
    bytes
}

fn png_crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 0 {
                crc >> 1
            } else {
                (crc >> 1) ^ 0xedb8_8320
            };
        }
    }
    !crc
}

#[test]
fn ordinary_decode_rejects_declared_dimensions_before_decoding_pixels() {
    let error = decode_ordinary_bytes(&declared_png(MAX_ORDINARY_IMAGE_EDGE + 1, 1))
        .expect_err("declared oversized image must be rejected");

    assert!(
        matches!(
            error,
            OrdinaryDecodeError::DimensionsTooLarge { .. }
                | OrdinaryDecodeError::PixelCountTooLarge { .. }
                | OrdinaryDecodeError::Rgba32fAllocationTooLarge { .. }
        ),
        "unexpected decode error: {error:?}"
    );
}

#[test]
fn ordinary_decode_rejects_declared_pixel_count_before_decoding_pixels() {
    // A width the pixel budget can exhaust while the edge limit still allows the
    // height, so the rejection is about pixel count and not about the edge.
    let width = MAX_ORDINARY_IMAGE_EDGE;
    let height = (MAX_ORDINARY_IMAGE_PIXELS / u64::from(width) + 1) as u32;
    let error = decode_ordinary_bytes(&declared_png(width, height))
        .expect_err("declared oversized pixel count must be rejected");

    assert!(
        matches!(
            error,
            OrdinaryDecodeError::PixelCountTooLarge { .. }
                | OrdinaryDecodeError::Rgba32fAllocationTooLarge { .. }
        ),
        "unexpected decode error: {error:?}"
    );
}

#[test]
fn ordinary_decode_accepts_a_camera_image_within_the_pixel_budget() {
    assert_eq!(validate_dimensions(4551, 3423), Ok(15_578_073));
}

#[test]
fn ordinary_decode_accepts_a_high_resolution_camera_image() {
    // 5638 x 3759 = 21.2 MP: the ordinary path used to reject this outright
    // while the RAW path accepted the same frame.
    assert_eq!(validate_dimensions(5638, 3759), Ok(21_193_242));
}

#[test]
fn ordinary_decode_rejects_encoded_payloads_above_the_byte_bound() {
    let bytes = vec![0_u8; MAX_ORDINARY_ENCODED_BYTES + 1];
    let error = decode_ordinary_bytes(&bytes).expect_err("encoded payload must be bounded");

    assert!(matches!(
        error,
        OrdinaryDecodeError::EncodedBytesTooLarge { .. }
    ));
}

fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/images/common")
        .join(name)
}

#[cfg(feature = "heic")]
#[test]
fn heic_files_decode_through_the_ordinary_path() {
    use rawweave_image::ColorDomain;
    // Synthetic gradient: red = x / 63, green = y / 31, blue = 128 / 255.
    for (name, tolerance) in [
        ("synthetic-gradient-8bit.heic", 1.0 / 255.0),
        ("synthetic-gradient-10bit.heic", 0.01),
    ] {
        let image = rawweave_batch::decode_ordinary_file(&fixture(name))
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(
            image.dimensions(),
            rawweave_image::Dimensions::new(64, 32),
            "{name}"
        );
        assert_eq!(image.color_domain(), ColorDomain::Srgb, "{name}");
        for (x, y) in [(0_u32, 0_u32), (63, 0), (0, 31), (63, 31), (21, 10)] {
            let pixel = image.pixels()[(y * 64 + x) as usize];
            let expected = [x as f32 / 63.0, y as f32 / 31.0, 128.0 / 255.0, 1.0];
            for channel in 0..4 {
                assert!(
                    (pixel[channel] - expected[channel]).abs() <= tolerance + 1e-6,
                    "{name} ({x}, {y}) channel {channel}: {pixel:?} vs {expected:?}"
                );
            }
        }
    }
}

#[cfg(feature = "heic")]
#[test]
fn malformed_heic_is_rejected_without_panicking() {
    let mut bytes = std::fs::read(fixture("synthetic-gradient-8bit.heic")).unwrap();
    bytes.truncate(bytes.len() / 2);
    assert!(rawweave_batch::decode_ordinary_bytes(&bytes).is_err());
    let mut corrupt = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic".to_vec();
    corrupt.extend_from_slice(&[0xff; 64]);
    assert!(rawweave_batch::decode_ordinary_bytes(&corrupt).is_err());
}

#[cfg(not(feature = "heic"))]
#[test]
fn heic_without_the_feature_says_how_to_enable_it() {
    let bytes = std::fs::read(fixture("synthetic-gradient-8bit.heic")).unwrap();
    let error = rawweave_batch::decode_ordinary_bytes(&bytes)
        .unwrap_err()
        .to_string();
    assert!(error.contains("heic"), "{error}");
}
