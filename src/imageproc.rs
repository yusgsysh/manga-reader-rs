//! Small image processing helpers used by the ExHentai image proxies (for
//! example, cropping a page thumbnail out of a sprite).
//!
//! The crop path works on already-decoded RGBA pixels and crops requested cells.
//! The sprite size cap is preserved so a small compressed header cannot be
//! decoded into an unbounded bitmap.

/// libwebp lossless compression effort used for cropped page thumbnails.
pub const DEFAULT_CROP_EFFORT: f32 = 80.0;

/// Maximum number of pixels allowed in a sprite sheet.
///
/// Compressed sprite input is bounded upstream, but a 16383x16383 WebP would
/// still decode to roughly 1 GiB, so the dimension check must happen before
/// decoding.
pub const MAX_SPRITE_PIXELS: usize = 16_000_000;

/// Minimum alpha value considered part of the visible thumbnail.
///
/// ExHentai letterboxes page thumbnails inside their sprite cell with fully
/// transparent padding; pixels below this value are treated as padding.
pub const ALPHA_THRESHOLD: u8 = 8;

/// A cropped (and optionally trimmed) RGBA image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CropResult {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Validates a sprite's dimensions against [`MAX_SPRITE_PIXELS`].
pub fn validate_sprite_dimensions(width: u32, height: u32) -> Result<(), String> {
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_SPRITE_PIXELS as u64
    {
        return Err(format!("sprite dimensions too large: {width}x{height}"));
    }
    Ok(())
}

/// Reads only the WebP header and validates the sprite size.
///
/// Callers can use this to reject an oversized sprite before allocating the
/// decoded RGBA buffer.
pub fn probe_sprite(data: &[u8]) -> Result<(u32, u32), String> {
    let (width, height) =
        parse_webp_dimensions(data).map_err(|err| format!("decode sprite config: {err}"))?;
    validate_sprite_dimensions(width, height)?;
    Ok((width, height))
}

/// Crops `(x, y, w, h)` out of an RGBA sprite and trims fully transparent
/// padding around the visible content.
///
/// The rectangle is expressed in the sprite's pixel coordinates and must be
/// non-empty and fully contained in the sprite bounds. Fully transparent
/// padding is trimmed so the result tightly bounds the page image, keeping
/// consumers from rendering the transparent letterbox as a solid border. A
/// fully transparent cell keeps the requested rectangle, mirroring the Go
/// implementation.
pub fn crop_and_trim(
    sprite_rgba: &[u8],
    sprite_w: u32,
    sprite_h: u32,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
) -> Result<CropResult, String> {
    validate_sprite_dimensions(sprite_w, sprite_h)?;

    let src_w = sprite_w as usize;
    let src_h = sprite_h as usize;
    let expected = src_w
        .checked_mul(src_h)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| format!("invalid sprite dimensions: {sprite_w}x{sprite_h}"))?;
    if sprite_rgba.len() != expected {
        return Err(format!(
            "invalid sprite buffer length: got {}, want {expected}",
            sprite_rgba.len()
        ));
    }

    let x2 = x.saturating_add(w);
    let y2 = y.saturating_add(h);
    let empty = w <= 0 || h <= 0;
    let contained = x >= 0 && y >= 0 && x2 <= i64::from(sprite_w) && y2 <= i64::from(sprite_h);
    if empty || !contained {
        return Err(format!(
            "crop rectangle out of bounds: ({x},{y})-({x2},{y2}) not in (0,0)-({sprite_w},{sprite_h})"
        ));
    }

    let x0 = x as usize;
    let y0 = y as usize;
    let rect_w = w as usize;
    let rect_h = h as usize;

    // Find the visible extent row by row within the requested rectangle
    // before copying any pixels, so the cell below is the only allocation.
    let mut min_x = x0 + rect_w;
    let mut min_y = y0 + rect_h;
    let mut max_x = x0;
    let mut max_y = y0;
    let mut any_visible = false;
    for py in y0..(y0 + rect_h) {
        let row_start = (py * src_w + x0) * 4;
        let row = &sprite_rgba[row_start..row_start + rect_w * 4];
        let mut row_min = rect_w;
        let mut row_max = 0usize;
        for (offset, pixel) in row.chunks_exact(4).enumerate() {
            if pixel[3] >= ALPHA_THRESHOLD {
                if offset < row_min {
                    row_min = offset;
                }
                row_max = offset + 1;
            }
        }
        if row_min < row_max {
            any_visible = true;
            if x0 + row_min < min_x {
                min_x = x0 + row_min;
            }
            if x0 + row_max > max_x {
                max_x = x0 + row_max;
            }
            if py < min_y {
                min_y = py;
            }
            max_y = py + 1;
        }
    }

    let (visible_x, visible_y, visible_w, visible_h) = if !any_visible {
        (x0, y0, rect_w, rect_h)
    } else {
        (min_x, min_y, max_x - min_x, max_y - min_y)
    };

    let mut rgba = Vec::with_capacity(visible_w * visible_h * 4);
    for py in visible_y..(visible_y + visible_h) {
        let start = (py * src_w + visible_x) * 4;
        rgba.extend_from_slice(&sprite_rgba[start..start + visible_w * 4]);
    }

    Ok(CropResult {
        width: visible_w as u32,
        height: visible_h as u32,
        rgba,
    })
}

fn parse_webp_dimensions(data: &[u8]) -> Result<(u32, u32), String> {
    if data.len() < 12 {
        return Err("truncated WebP header".to_string());
    }
    if &data[0..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return Err("invalid WebP signature".to_string());
    }

    let mut pos = 12usize;
    while pos + 8 <= data.len() {
        let fourcc = &data[pos..pos + 4];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
            as usize;
        let payload = pos + 8;

        match fourcc {
            b"VP8X" => {
                if size < 10 || payload + 10 > data.len() {
                    return Err("truncated VP8X chunk".to_string());
                }
                let width = read_u24_le(&data[payload + 4..payload + 7]) + 1;
                let height = read_u24_le(&data[payload + 7..payload + 10]) + 1;
                return Ok((width, height));
            }
            b"VP8 " => {
                if size < 10 || payload + 10 > data.len() {
                    return Err("truncated VP8 chunk".to_string());
                }
                if data[payload + 3] != 0x9d
                    || data[payload + 4] != 0x01
                    || data[payload + 5] != 0x2a
                {
                    return Err("invalid VP8 start code".to_string());
                }
                let width =
                    u32::from(u16::from_le_bytes([data[payload + 6], data[payload + 7]]) & 0x3fff);
                let height =
                    u32::from(u16::from_le_bytes([data[payload + 8], data[payload + 9]]) & 0x3fff);
                return Ok((width, height));
            }
            b"VP8L" => {
                if size < 5 || payload + 5 > data.len() {
                    return Err("truncated VP8L chunk".to_string());
                }
                if data[payload] != 0x2f {
                    return Err("invalid VP8L signature".to_string());
                }
                let bits = u32::from_le_bytes([
                    data[payload + 1],
                    data[payload + 2],
                    data[payload + 3],
                    data[payload + 4],
                ]);
                let width = (bits & 0x3fff) + 1;
                let height = ((bits >> 14) & 0x3fff) + 1;
                return Ok((width, height));
            }
            _ => {}
        }

        let padded = size
            .checked_add(size & 1)
            .ok_or_else(|| "invalid chunk size".to_string())?;
        pos = payload
            .checked_add(padded)
            .ok_or_else(|| "invalid chunk size".to_string())?;
    }

    Err("missing image dimensions".to_string())
}

fn read_u24_le(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) | (u32::from(bytes[1]) << 8) | (u32::from(bytes[2]) << 16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn webp_header(width: u32, height: u32) -> Vec<u8> {
        let le24 = |value: u32| [value as u8, (value >> 8) as u8, (value >> 16) as u8];
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&22u32.to_le_bytes());
        bytes.extend_from_slice(b"WEBP");
        bytes.extend_from_slice(b"VP8X");
        bytes.extend_from_slice(&10u32.to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        bytes.extend_from_slice(&le24(width - 1));
        bytes.extend_from_slice(&le24(height - 1));
        bytes
    }

    #[test]
    fn crops_and_trims_transparent_padding() {
        let mut sprite = vec![0u8; 10 * 10 * 4];
        for y in 2..8 {
            for x in 2..8 {
                let i = (y * 10 + x) * 4;
                sprite[i] = 200;
                sprite[i + 1] = 50;
                sprite[i + 2] = 50;
                sprite[i + 3] = 255;
            }
        }

        let crop = crop_and_trim(&sprite, 10, 10, 0, 0, 10, 10).expect("crop");
        assert_eq!(crop.width, 6);
        assert_eq!(crop.height, 6);
        assert_eq!(crop.rgba.len(), 6 * 6 * 4);
        assert_eq!(&crop.rgba[0..4], &[200, 50, 50, 255]);
    }

    #[test]
    fn fully_transparent_cell_keeps_requested_rectangle() {
        let sprite = vec![0u8; 8 * 8 * 4];
        let crop = crop_and_trim(&sprite, 8, 8, 2, 2, 4, 4).expect("crop");
        assert_eq!(crop.width, 4);
        assert_eq!(crop.height, 4);
        assert!(crop.rgba.iter().all(|&byte| byte == 0));
    }

    #[test]
    fn alpha_threshold_is_inclusive() {
        let mut sprite = vec![0u8; 20];
        // Alpha 7 is treated as transparent padding.
        sprite[4..8].copy_from_slice(&[10, 20, 30, 7]);
        // Alpha 8 is visible.
        sprite[12..16].copy_from_slice(&[40, 50, 60, 8]);

        let crop = crop_and_trim(&sprite, 5, 1, 0, 0, 5, 1).expect("crop");
        assert_eq!(crop.width, 1);
        assert_eq!(crop.height, 1);
        assert_eq!(crop.rgba, vec![40, 50, 60, 8]);
    }

    #[test]
    fn rejects_rectangles_outside_the_sprite() {
        let sprite = vec![0u8; 12 * 4 * 4];

        let err = crop_and_trim(&sprite, 12, 4, 8, 0, 12, 4).expect_err("out of bounds");
        assert!(err.starts_with("crop rectangle out of bounds"));
        assert!(err.contains("(8,0)-(20,4)"));
        assert!(err.contains("not in (0,0)-(12,4)"));

        let err = crop_and_trim(&sprite, 12, 4, 0, 0, 0, 0).expect_err("empty rectangle");
        assert!(err.starts_with("crop rectangle out of bounds"));

        let err = crop_and_trim(&sprite, 12, 4, -1, 0, 1, 1).expect_err("negative origin");
        assert!(err.starts_with("crop rectangle out of bounds"));
    }

    #[test]
    fn validates_sprite_buffer_and_dimensions() {
        let err = crop_and_trim(&[0u8; 3], 2, 2, 0, 0, 1, 1).expect_err("buffer too short");
        assert!(err.contains("invalid sprite buffer length"));

        let err = validate_sprite_dimensions(5000, 5000).expect_err("too many pixels");
        assert_eq!(err, "sprite dimensions too large: 5000x5000");

        let err = validate_sprite_dimensions(0, 5).expect_err("zero width");
        assert_eq!(err, "sprite dimensions too large: 0x5");
    }

    #[test]
    fn probes_sprite_header_and_rejects_oversized_canvas() {
        assert_eq!(probe_sprite(&webp_header(10, 10)).expect("probe"), (10, 10));

        let err = probe_sprite(&webp_header(5000, 5000)).expect_err("oversized canvas");
        assert_eq!(err, "sprite dimensions too large: 5000x5000");

        let err = probe_sprite(b"not a webp").expect_err("invalid data");
        assert!(err.starts_with("decode sprite config:"));
    }
}
