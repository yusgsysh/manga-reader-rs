//! WebP codec backend selection and startup verification.
//!
//! The native backend uses the `webp` crate, a safe wrapper over libwebp built
//! statically into the binary from vendored C sources by `libwebp-sys`.
//! `WEBP_BACKEND` selects between that static native codec and the pure-Rust
//! `image-webp` codec. `auto` and `libwebp` use the native binding when it is
//! compiled in; `rust` requires a build with the `pureonly` Cargo feature
//! (which compiles out the native binding), because the backend is selected at
//! compile time.
//!
//! Before serving, the selected backend is exercised with a real 8x8
//! encode/decode round trip containing a transparent pixel.

use std::io::Cursor;

use image_webp::{ColorType, EncoderParams, WebPDecoder, WebPEncoder};
#[cfg(all(feature = "native-webp", not(feature = "pureonly")))]
use webp::{Decoder as NativeDecoder, Encoder as NativeEncoder};

const DEFAULT_QUALITY: f32 = 75.0;
const SELF_TEST_SIZE: u32 = 8;
const SELF_TEST_QUALITY: f32 = 80.0;

/// Operator-facing `WEBP_BACKEND` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendMode {
    /// Prefer the native libwebp binding when compiled in.
    Auto,
    /// Require the native libwebp binding; fail startup without it.
    LibWebP,
    /// Require the pure-Rust backend (only in a `pureonly` build).
    Pure,
}

/// Alias matching the Go type name.
pub type Mode = BackendMode;

impl BackendMode {
    pub fn as_str(self) -> &'static str {
        match self {
            BackendMode::Auto => "auto",
            BackendMode::LibWebP => "libwebp",
            BackendMode::Pure => "rust",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        parse_mode(raw)
    }
}

/// Parses a `WEBP_BACKEND` value. Empty means `auto`.
pub fn parse_mode(raw: &str) -> Result<BackendMode, String> {
    match raw.trim().to_lowercase().as_str() {
        "" | "auto" => Ok(BackendMode::Auto),
        "libwebp" => Ok(BackendMode::LibWebP),
        "rust" => Ok(BackendMode::Pure),
        _ => Err(format!(
            "unsupported WEBP_BACKEND {raw:?}: use auto, libwebp or rust"
        )),
    }
}

/// Resolution details for the active backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub mode: BackendMode,
    pub backend: &'static str,
    /// Native binding description, when the libwebp backend is active.
    pub library: Option<&'static str>,
    pub arch: &'static str,
    /// Explains a pure-backend selection or fallback.
    pub reason: Option<String>,
}

/// A decoded WebP image in RGBA byte order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Resolved WebP codec.
#[derive(Clone)]
pub struct WebpCodec {
    status: Status,
}

impl WebpCodec {
    /// The active backend name: `"libwebp"` or `"rust"`.
    pub fn backend(&self) -> &'static str {
        self.status.backend
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    /// Encodes RGBA pixels as lossy WebP.
    ///
    /// Quality follows the Go wrapper: values at or below zero use the default
    /// (75), and values above 100 are clamped to 100.
    pub fn encode_rgba(
        &self,
        rgba: &[u8],
        width: u32,
        height: u32,
        quality: f32,
    ) -> Result<Vec<u8>, String> {
        validate_rgba_buffer(rgba, width, height)?;
        let quality = normalize_quality(quality);

        #[cfg(all(feature = "native-webp", not(feature = "pureonly")))]
        if self.status.backend == "libwebp" {
            return encode_native(rgba, width, height, quality);
        }

        encode_pure(rgba, width, height, quality)
    }

    /// Decodes a WebP image into RGBA pixels.
    pub fn decode(&self, data: &[u8]) -> Result<DecodedImage, String> {
        #[cfg(all(feature = "native-webp", not(feature = "pureonly")))]
        if self.status.backend == "libwebp" {
            return decode_native(data);
        }

        decode_pure(data)
    }

    /// Records the resolved backend at startup.
    ///
    /// [`resolve`] already calls this; the method is exposed for callers that
    /// construct or re-log a codec status themselves.
    pub fn log(&self) {
        let status = &self.status;
        if status.backend == "libwebp" {
            let library = status.library.unwrap_or("libwebp (static via webp crate)");
            crate::log_event!(
                Info,
                "WebP backend: libwebp",
                "backend" => status.backend,
                "mode" => status.mode.as_str(),
                "arch" => status.arch,
                "binding" => "webp",
                "library" => library,
            );
            return;
        }

        match &status.reason {
            Some(reason) => {
                if status.mode == BackendMode::Pure {
                    crate::log_event!(
                        Info,
                        "WebP backend: rust",
                        "backend" => status.backend,
                        "mode" => status.mode.as_str(),
                        "arch" => status.arch,
                        "reason" => reason,
                    );
                } else {
                    crate::log_event!(
                        Warn,
                        "WebP backend: rust",
                        "backend" => status.backend,
                        "mode" => status.mode.as_str(),
                        "arch" => status.arch,
                        "reason" => reason,
                    );
                }
            }
            None => {
                if status.mode == BackendMode::Pure {
                    crate::log_event!(
                        Info,
                        "WebP backend: rust",
                        "backend" => status.backend,
                        "mode" => status.mode.as_str(),
                        "arch" => status.arch,
                    );
                } else {
                    crate::log_event!(
                        Warn,
                        "WebP backend: rust",
                        "backend" => status.backend,
                        "mode" => status.mode.as_str(),
                        "arch" => status.arch,
                    );
                }
            }
        }
    }
}

/// Resolves `WEBP_BACKEND`, verifies the selected backend with a round trip,
/// and logs the outcome.
///
/// With the `native-webp` feature (the default), `auto` and `libwebp` both use
/// the statically linked libwebp binding and fail startup if its self-test
/// fails. `rust` requires a `pureonly` build.
#[cfg(all(feature = "native-webp", not(feature = "pureonly")))]
pub fn resolve(raw: &str) -> Result<WebpCodec, String> {
    let mode = parse_mode(raw)?;
    let mut status = base_status(mode);

    match mode {
        BackendMode::Pure => Err("WEBP_BACKEND=rust requires a binary built with the pureonly Cargo feature (pure-Rust WebP only)".to_string()),
        BackendMode::LibWebP | BackendMode::Auto => {
            self_test_native().map_err(|err| {
                format!("libwebp failed the WebP round-trip self-test: {err}")
            })?;
            apply_native_status(&mut status);
            let codec = WebpCodec { status };
            codec.log();
            Ok(codec)
        }
    }
}

/// Resolves `WEBP_BACKEND` in a build without the native libwebp binding.
#[cfg(not(all(feature = "native-webp", not(feature = "pureonly"))))]
pub fn resolve(raw: &str) -> Result<WebpCodec, String> {
    let mode = parse_mode(raw)?;
    let mut status = base_status(mode);

    match mode {
        BackendMode::LibWebP => {
            let message = if cfg!(feature = "pureonly") {
                "WEBP_BACKEND=libwebp is not available in a pureonly build (pure-Rust WebP only)"
            } else {
                "WEBP_BACKEND=libwebp is not available: the native-webp feature is disabled"
            };
            return Err(message.to_string());
        }
        BackendMode::Pure | BackendMode::Auto => {
            status.backend = "rust";
            status.reason = Some(
                if cfg!(feature = "pureonly") {
                    "built with pureonly feature"
                } else {
                    "libwebp backend not compiled in"
                }
                .to_string(),
            );
        }
    }

    self_test_pure()
        .map_err(|err| format!("pure-Rust WebP backend failed the round-trip self-test: {err}"))?;
    let codec = WebpCodec { status };
    codec.log();
    Ok(codec)
}

fn base_status(mode: BackendMode) -> Status {
    Status {
        mode,
        backend: "rust",
        library: None,
        arch: go_arch(),
        reason: None,
    }
}

fn go_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "x86" => "386",
        "aarch64" => "arm64",
        "powerpc64" => {
            if cfg!(target_endian = "little") {
                "ppc64le"
            } else {
                "ppc64"
            }
        }
        "loongarch64" => "loong64",
        "wasm32" => "wasm",
        other => other,
    }
}

fn normalize_quality(quality: f32) -> f32 {
    if !quality.is_finite() || quality <= 0.0 {
        DEFAULT_QUALITY
    } else if quality > 100.0 {
        100.0
    } else {
        quality
    }
}

fn validate_rgba_buffer(rgba: &[u8], width: u32, height: u32) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err(format!("encode webp: invalid dimensions {width}x{height}"));
    }
    if width > i32::MAX as u32 || height > i32::MAX as u32 {
        return Err(format!(
            "encode webp: dimensions too large: {width}x{height}"
        ));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| format!("encode webp: dimensions too large: {width}x{height}"))?;
    if rgba.len() != expected {
        return Err(format!(
            "encode webp: rgba buffer length {} does not match {width}x{height}x4 ({expected})",
            rgba.len()
        ));
    }
    Ok(())
}

#[cfg(all(feature = "native-webp", not(feature = "pureonly")))]
fn apply_native_status(status: &mut Status) {
    status.backend = "libwebp";
    status.library = Some("libwebp (static via webp crate)");
}

#[cfg(all(feature = "native-webp", not(feature = "pureonly")))]
fn encode_native(rgba: &[u8], width: u32, height: u32, quality: f32) -> Result<Vec<u8>, String> {
    let encoder = NativeEncoder::from_rgba(rgba, width, height);
    let encoded = encoder
        .encode_simple(false, quality)
        .map_err(|err| format!("encode webp: libwebp returned {err:?}"))?;
    if encoded.is_empty() {
        return Err("encode webp: libwebp encoder returned no data".to_string());
    }
    Ok(encoded.to_vec())
}

#[cfg(all(feature = "native-webp", not(feature = "pureonly")))]
fn decode_native(data: &[u8]) -> Result<DecodedImage, String> {
    if data.is_empty() {
        return Err("decode webp: empty input".to_string());
    }
    let image = NativeDecoder::new(data)
        .decode()
        .ok_or_else(|| "decode webp: libwebp decoder failed".to_string())?;
    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 {
        return Err(format!("decode webp: invalid dimensions {width}x{height}"));
    }
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "decode webp: image too large".to_string())?;
    let rgba_len = pixels
        .checked_mul(4)
        .ok_or_else(|| "decode webp: image too large".to_string())?;
    let raw = &*image;

    let rgba = if image.is_alpha() {
        if raw.len() != rgba_len {
            return Err(format!(
                "decode webp: unexpected RGBA buffer length {} (expected {rgba_len})",
                raw.len()
            ));
        }
        raw.to_vec()
    } else {
        let rgb_len = pixels
            .checked_mul(3)
            .ok_or_else(|| "decode webp: image too large".to_string())?;
        if raw.len() != rgb_len {
            return Err(format!(
                "decode webp: unexpected RGB buffer length {} (expected {rgb_len})",
                raw.len()
            ));
        }
        let mut rgba = Vec::with_capacity(rgba_len);
        for chunk in raw.chunks_exact(3) {
            rgba.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
        }
        rgba
    };

    Ok(DecodedImage {
        width,
        height,
        rgba,
    })
}

#[cfg(all(feature = "native-webp", not(feature = "pureonly")))]
fn self_test_native() -> Result<(), String> {
    let (rgba, size) = self_test_image();
    let encoded = encode_native(&rgba, size, size, SELF_TEST_QUALITY)
        .map_err(|err| format!("encode: {err}"))?;
    if encoded.is_empty() {
        return Err("encode produced no data".to_string());
    }
    let decoded = decode_native(&encoded).map_err(|err| format!("decode: {err}"))?;
    check_self_test_image(&decoded, size)
}

fn encode_pure(rgba: &[u8], width: u32, height: u32, quality: f32) -> Result<Vec<u8>, String> {
    let mut params = EncoderParams::default();
    params.use_lossy = true;
    params.lossy_quality = quality.round() as u8;

    let mut out = Vec::new();
    let mut encoder = WebPEncoder::new(&mut out);
    encoder.set_params(params);
    encoder
        .encode(rgba, width, height, ColorType::Rgba8)
        .map_err(|err| format!("encode webp: {err}"))?;
    Ok(out)
}

fn decode_pure(data: &[u8]) -> Result<DecodedImage, String> {
    let mut decoder =
        WebPDecoder::new(Cursor::new(data)).map_err(|err| format!("decode webp: {err}"))?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err(format!("decode webp: invalid dimensions {width}x{height}"));
    }

    let has_alpha = decoder.has_alpha();
    let buf_size = decoder
        .output_buffer_size()
        .ok_or_else(|| "decode webp: image too large".to_string())?;
    let mut buf = vec![0u8; buf_size];
    decoder
        .read_image(&mut buf)
        .map_err(|err| format!("decode webp: {err}"))?;

    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "decode webp: image too large".to_string())?;
    let expected = pixels
        .checked_mul(4)
        .ok_or_else(|| "decode webp: image too large".to_string())?;

    let rgba = if has_alpha {
        if buf.len() != expected {
            return Err(format!(
                "decode webp: unexpected RGBA buffer length {} (expected {expected})",
                buf.len()
            ));
        }
        buf
    } else {
        let mut rgba = Vec::with_capacity(expected);
        for chunk in buf.chunks_exact(3) {
            rgba.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
        }
        if rgba.len() != expected {
            return Err(format!(
                "decode webp: unexpected RGB buffer length {} (expected {})",
                buf.len(),
                expected / 4 * 3
            ));
        }
        rgba
    };

    Ok(DecodedImage {
        width,
        height,
        rgba,
    })
}

fn self_test_image() -> (Vec<u8>, u32) {
    let size = SELF_TEST_SIZE;
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let i = ((y * size + x) * 4) as usize;
            rgba[i] = (x * 32) as u8;
            rgba[i + 1] = (y * 32) as u8;
            rgba[i + 2] = 128;
            rgba[i + 3] = 255;
        }
    }
    // One transparent corner proves the alpha plane survives the codec.
    rgba[0..4].copy_from_slice(&[0, 0, 0, 0]);
    (rgba, size)
}

fn check_self_test_image(decoded: &DecodedImage, size: u32) -> Result<(), String> {
    if decoded.width != size || decoded.height != size {
        return Err(format!(
            "decoded bounds = {}x{}, want {size}x{size}",
            decoded.width, decoded.height
        ));
    }
    let expected = (size as usize) * (size as usize) * 4;
    if decoded.rgba.len() < expected {
        return Err(format!(
            "decoded buffer length = {}, want {expected}",
            decoded.rgba.len()
        ));
    }

    let transparent = u32::from(decoded.rgba[3]) * 0x101;
    if transparent > 0x1000 {
        return Err(format!(
            "transparent pixel decoded with alpha {transparent}"
        ));
    }

    let center = ((size / 2) * size + size / 2) as usize * 4 + 3;
    let opaque = u32::from(decoded.rgba[center]) * 0x101;
    if opaque < 0x8000 {
        return Err(format!("opaque pixel decoded with alpha {opaque}"));
    }
    Ok(())
}

#[cfg(any(not(all(feature = "native-webp", not(feature = "pureonly"))), test))]
fn self_test_pure() -> Result<(), String> {
    let (rgba, size) = self_test_image();
    let encoded = encode_pure(&rgba, size, size, SELF_TEST_QUALITY)
        .map_err(|err| format!("encode: {err}"))?;
    if encoded.is_empty() {
        return Err("encode produced no data".to_string());
    }
    let decoded = decode_pure(&encoded).map_err(|err| format!("decode: {err}"))?;
    check_self_test_image(&decoded, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_codec_traits<T: Clone + Send + Sync>() {}

    fn pure_codec_for_test() -> WebpCodec {
        let mut status = base_status(BackendMode::Pure);
        status.backend = "rust";
        status.reason = Some("test".to_string());
        WebpCodec { status }
    }

    #[test]
    fn codec_is_clone_send_sync() {
        assert_codec_traits::<WebpCodec>();
    }

    #[test]
    fn parse_mode_matches_go() {
        let cases = [
            ("", BackendMode::Auto),
            ("auto", BackendMode::Auto),
            (" AUTO ", BackendMode::Auto),
            ("libwebp", BackendMode::LibWebP),
            ("rust", BackendMode::Pure),
        ];
        for (raw, want) in cases {
            assert_eq!(parse_mode(raw).expect("valid mode"), want);
            assert_eq!(BackendMode::parse(raw).expect("valid mode"), want);
        }
        for raw in ["wasm", "native"] {
            let err = parse_mode(raw).expect_err("invalid mode");
            assert!(err.contains("unsupported WEBP_BACKEND"));
            assert!(err.contains(raw));
        }
    }

    #[test]
    fn quality_clamping_matches_go() {
        assert!((normalize_quality(0.0) - 75.0).abs() < f32::EPSILON);
        assert!((normalize_quality(-10.0) - 75.0).abs() < f32::EPSILON);
        assert!((normalize_quality(150.0) - 100.0).abs() < f32::EPSILON);
        assert!((normalize_quality(80.0) - 80.0).abs() < f32::EPSILON);
    }

    #[test]
    fn pure_round_trip_preserves_dimensions_and_alpha() {
        let codec = pure_codec_for_test();
        assert_eq!(codec.backend(), "rust");

        let (rgba, size) = self_test_image();
        let encoded = codec
            .encode_rgba(&rgba, size, size, 80.0)
            .expect("encode pure webp");
        assert!(!encoded.is_empty());

        let decoded = codec.decode(&encoded).expect("decode pure webp");
        assert_eq!(decoded.width, size);
        assert_eq!(decoded.height, size);
        assert_eq!(decoded.rgba.len(), (size * size * 4) as usize);
        assert!(decoded.rgba[3] <= 15);
        let center = ((size / 2) * size + size / 2) as usize * 4 + 3;
        assert!(decoded.rgba[center] >= 128);
    }

    #[test]
    fn pure_decoder_expands_rgb_to_rgba() {
        let mut encoded = Vec::new();
        let encoder = WebPEncoder::new(&mut encoded);
        encoder
            .encode(&[255, 0, 0, 0, 255, 0], 2, 1, ColorType::Rgb8)
            .expect("encode rgb webp");

        let decoded = decode_pure(&encoded).expect("decode rgb webp");
        assert_eq!(decoded.width, 2);
        assert_eq!(decoded.height, 1);
        assert_eq!(decoded.rgba.len(), 8);
        assert_eq!(decoded.rgba[3], 255);
        assert_eq!(decoded.rgba[7], 255);
    }

    #[test]
    fn validation_and_errors_are_reported() {
        let codec = pure_codec_for_test();

        let err = codec
            .encode_rgba(&[0u8; 3], 1, 1, 80.0)
            .expect_err("short buffer");
        assert!(err.contains("rgba buffer length"));

        let err = codec
            .encode_rgba(&[], 0, 1, 80.0)
            .expect_err("zero dimension");
        assert!(err.contains("invalid dimensions"));

        assert!(codec.decode(b"not a webp").is_err());
        assert!(decode_pure(b"not a webp").is_err());
        assert!(self_test_pure().is_ok());
    }

    #[cfg(all(feature = "native-webp", not(feature = "pureonly")))]
    #[test]
    fn native_webp_binding_round_trip_and_rgb_expansion() {
        let codec = resolve("auto").expect("auto native webp");
        assert_eq!(codec.backend(), "libwebp");
        assert_eq!(
            codec.status().library,
            Some("libwebp (static via webp crate)")
        );

        let explicit = resolve("libwebp").expect("explicit native webp");
        assert_eq!(explicit.backend(), "libwebp");

        let (rgba, size) = self_test_image();
        let encoded = codec
            .encode_rgba(&rgba, size, size, 80.0)
            .expect("encode native webp");
        assert!(!encoded.is_empty());
        let decoded = codec.decode(&encoded).expect("decode native webp");
        assert_eq!(decoded.width, size);
        assert_eq!(decoded.height, size);
        assert_eq!(decoded.rgba.len(), (size * size * 4) as usize);
        assert!(decoded.rgba[3] <= 15);
        let center = ((size / 2) * size + size / 2) as usize * 4 + 3;
        assert!(decoded.rgba[center] >= 128);

        let mut rgb = Vec::new();
        let encoder = WebPEncoder::new(&mut rgb);
        encoder
            .encode(&[255, 0, 0, 0, 255, 0], 2, 1, ColorType::Rgb8)
            .expect("encode rgb webp");
        let decoded = codec.decode(&rgb).expect("decode rgb webp natively");
        assert_eq!(decoded.width, 2);
        assert_eq!(decoded.height, 1);
        assert_eq!(decoded.rgba.len(), 8);
        assert_eq!(decoded.rgba[3], 255);
        assert_eq!(decoded.rgba[7], 255);
    }

    #[cfg(all(feature = "native-webp", not(feature = "pureonly")))]
    #[test]
    fn rust_mode_requires_pureonly_build() {
        let err = match resolve("rust") {
            Ok(_) => panic!("rust must be rejected without the pureonly feature"),
            Err(err) => err,
        };
        assert!(err.contains("pureonly"));
    }

    #[cfg(feature = "pureonly")]
    #[test]
    fn pureonly_build_forces_and_requires_pure_backend() {
        let auto = resolve("auto").expect("auto in pureonly build");
        assert_eq!(auto.backend(), "rust");
        assert_eq!(
            auto.status().reason.as_deref(),
            Some("built with pureonly feature")
        );

        let pure = resolve("rust").expect("rust in pureonly build");
        assert_eq!(pure.backend(), "rust");

        let err = match resolve("libwebp") {
            Ok(_) => panic!("libwebp must be rejected in a pureonly build"),
            Err(err) => err,
        };
        assert!(err.contains("pureonly"));
    }
}
