//! Property tests encoding invariants and historical regressions.
//!
//! The generator is a deterministic xorshift so failing cases are always
//! reproducible from the fixed seeds below.

use chrono::Utc;
use manga_reader::config::{
    normalize_cookie_value, normalize_site, parse_cookie_string, parse_go_duration, Config,
    CookieConfig,
};
use manga_reader::crypto::{
    constant_time_eq, generate_recovery_codes, generate_sync_key, normalize_recovery_code, open,
    recovery_code_hash, seal, sha256_hex, token_hash, user_cookie_key, TokenManager,
};
use manga_reader::exhentai::{
    build_search_query, classify_page, gallery_url_at, is_blocked_internal_host,
    is_dangerous_content_type, is_permanent_upstream_error, page_url_gallery_id, parse_gallery_url,
    parse_stars, safe_image_content_type, site_base_url, torrent_filename,
    validate_page_thumbnail_url, validate_page_url, validate_thumbnail_url, validate_upstream_url,
    ExError, PageClass, SearchOptions,
};
use manga_reader::handlers::image::{
    IMMUTABLE_CACHE_CONTROL, LIVE_IMAGE_CACHE_CONTROL, THUMBNAIL_CACHE_CONTROL,
};
use manga_reader::imagecache::{
    cache_key, crop_cache_key, image_cache_key, sha256_hex as cache_sha256_hex, sprite_cache_key,
    thumbnail_cache_key, CACHE_KEY_LENGTH,
};
use manga_reader::imageproc::{
    crop_and_trim, probe_sprite, validate_sprite_dimensions, CropResult, ALPHA_THRESHOLD,
    MAX_SPRITE_PIXELS,
};
use manga_reader::models::{map_category, parse_tags, Tag};
use manga_reader::prefill::{
    ascii_fallback, prefill_archive_key, prefill_zip_filename, rfc5987_escape,
    zip_content_disposition,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9e37_79b9_7f4a_7c15 | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn bool(&mut self) -> bool {
        self.next() & 1 == 0
    }

    fn byte(&mut self) -> u8 {
        (self.next() & 0xff) as u8
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.byte()).collect()
    }

    fn ascii(&mut self, len: usize, alphabet: &[u8]) -> String {
        let mut out = String::with_capacity(len);
        for _ in 0..len {
            out.push(alphabet[self.below(alphabet.len())] as char);
        }
        out
    }
}

fn reference_crop(
    sprite_rgba: &[u8],
    sprite_w: u32,
    sprite_h: u32,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
) -> Result<CropResult, String> {
    if validate_sprite_dimensions(sprite_w, sprite_h).is_err() {
        return Err("dimensions".to_string());
    }
    let src_w = sprite_w as usize;
    let src_h = sprite_h as usize;
    if sprite_rgba.len() != src_w * src_h * 4 {
        return Err("length".to_string());
    }
    let x2 = x + w;
    let y2 = y + h;
    if w <= 0 || h <= 0 || x < 0 || y < 0 || x2 > i64::from(sprite_w) || y2 > i64::from(sprite_h) {
        return Err("bounds".to_string());
    }
    let x0 = x as usize;
    let y0 = y as usize;
    let rect_w = w as usize;
    let rect_h = h as usize;
    let mut min_x = x0 + rect_w;
    let mut min_y = y0 + rect_h;
    let mut max_x = x0;
    let mut max_y = y0;
    for py in y0..y0 + rect_h {
        for px in x0..x0 + rect_w {
            if sprite_rgba[(py * src_w + px) * 4 + 3] >= ALPHA_THRESHOLD {
                min_x = min_x.min(px);
                min_y = min_y.min(py);
                max_x = max_x.max(px + 1);
                max_y = max_y.max(py + 1);
            }
        }
    }
    let (vx, vy, vw, vh) = if min_x >= max_x || min_y >= max_y {
        (x0, y0, rect_w, rect_h)
    } else {
        (min_x, min_y, max_x - min_x, max_y - min_y)
    };
    let mut rgba = Vec::with_capacity(vw * vh * 4);
    for py in vy..vy + vh {
        let start = (py * src_w + vx) * 4;
        rgba.extend_from_slice(&sprite_rgba[start..start + vw * 4]);
    }
    Ok(CropResult {
        width: vw as u32,
        height: vh as u32,
        rgba,
    })
}

fn webp_vp8x_header(width: u32, height: u32) -> Vec<u8> {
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
fn optimized_crop_matches_scan_reference() {
    let mut rng = Rng::new(0xc50f_0001);
    for _ in 0..300 {
        let w = 1 + rng.below(12) as u32;
        let h = 1 + rng.below(12) as u32;
        let mut sprite = rng.bytes((w * h * 4) as usize);
        // Bias some pixels to transparent/edge alpha values so trimming is exercised.
        for pixel in sprite.chunks_exact_mut(4) {
            match rng.below(4) {
                0 => pixel[3] = 0,
                1 => pixel[3] = ALPHA_THRESHOLD - 1,
                2 => pixel[3] = ALPHA_THRESHOLD,
                _ => {}
            }
        }
        let x = rng.below(w as usize) as i64;
        let y = rng.below(h as usize) as i64;
        let rw = 1 + rng.below(w as usize - x as usize) as i64;
        let rh = 1 + rng.below(h as usize - y as usize) as i64;
        let got = crop_and_trim(&sprite, w, h, x, y, rw, rh);
        let want = reference_crop(&sprite, w, h, x, y, rw, rh);
        match (got, want) {
            (Ok(got), Ok(want)) => {
                assert_eq!(got, want);
                assert!(got.width <= rw as u32);
                assert!(got.height <= rh as u32);
                assert_eq!(got.rgba.len(), (got.width * got.height * 4) as usize);
                if got.width != rw as u32 || got.height != rh as u32 {
                    let all_transparent = got.rgba.chunks_exact(4).all(|p| p[3] < ALPHA_THRESHOLD);
                    assert!(!all_transparent);
                }
            }
            (Err(_), Err(_)) => {}
            (a, b) => panic!("crop mismatch: got={a:?} want={b:?}"),
        }
    }
}

#[test]
fn crop_rejects_out_of_bounds_and_bad_buffers() {
    let mut rng = Rng::new(0xc50f_0002);
    for _ in 0..100 {
        let w = 1 + rng.below(10) as u32;
        let h = 1 + rng.below(10) as u32;
        let sprite = vec![0u8; (w * h * 4) as usize];
        assert!(crop_and_trim(&sprite, w, h, -1, 0, 1, 1).is_err());
        assert!(crop_and_trim(&sprite, w, h, 0, 0, 0, 1).is_err());
        assert!(crop_and_trim(&sprite, w, h, 0, 0, i64::from(w) + 1, 1).is_err());
        assert!(crop_and_trim(&sprite, w, h, i64::from(w), 0, 1, 1).is_err());
        let short = &sprite[..sprite.len().saturating_sub(1)];
        assert!(crop_and_trim(short, w, h, 0, 0, 1, 1).is_err());
    }
}

#[test]
fn probe_accepts_valid_headers_only_within_pixel_cap() {
    let mut rng = Rng::new(0xc50f_0003);
    for _ in 0..200 {
        let w = 1 + rng.below(5000) as u32;
        let h = 1 + rng.below(5000) as u32;
        let header = webp_vp8x_header(w, h);
        let result = probe_sprite(&header);
        if u64::from(w) * u64::from(h) <= MAX_SPRITE_PIXELS as u64 {
            assert_eq!(result.expect("valid header"), (w, h));
        } else {
            assert!(result.is_err(), "oversized {w}x{h} must be rejected");
        }
    }
    assert!(probe_sprite(&webp_vp8x_header(4000, 4000)).is_ok());
    assert_eq!(4000 * 4000, MAX_SPRITE_PIXELS);
    assert!(probe_sprite(&webp_vp8x_header(4001, 4000)).is_err());
    assert!(probe_sprite(b"RIFF").is_err());
    assert!(probe_sprite(b"not a webp").is_err());
}

#[test]
fn cache_keys_are_pure_functions_of_url_and_rectangle() {
    let mut rng = Rng::new(0xc50f_0004);
    let alphabet = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_/.?=&";
    for _ in 0..100 {
        let url = format!(
            "https://exhentai.org/s/{}/{}",
            rng.next(),
            rng.ascii(16, alphabet)
        );
        let digest = hex::encode(Sha256::digest(url.as_bytes()));
        assert_eq!(digest.len(), CACHE_KEY_LENGTH);
        assert_eq!(sha256_hex(url.as_bytes()), digest);
        assert_eq!(cache_sha256_hex(&url), digest);
        assert_eq!(image_cache_key(&url), format!("images/{digest}"));
        assert_eq!(thumbnail_cache_key(&url), format!("thumbnail/{digest}"));
        assert_eq!(sprite_cache_key(&url), format!("sprite/{digest}"));
        assert_eq!(cache_key("crop/", &url), format!("crop/{digest}"));
        let coords = [
            rng.below(3000) as i64,
            rng.below(3000) as i64,
            1 + rng.below(500) as i64,
            1 + rng.below(500) as i64,
        ];
        let key = crop_cache_key(&url, coords[0], coords[1], coords[2], coords[3]);
        assert!(key.starts_with("crop/"));
        assert_eq!(
            key,
            cache_key(
                "crop/",
                &format!(
                    "{}|{}|{}|{}|{}",
                    url, coords[0], coords[1], coords[2], coords[3]
                )
            )
        );
        let mut changed = coords;
        changed[rng.below(4)] += 1;
        assert_ne!(
            key,
            crop_cache_key(&url, changed[0], changed[1], changed[2], changed[3])
        );
    }
}

#[test]
fn seal_open_roundtrip_and_tamper_rejection() {
    let mut rng = Rng::new(0xc50f_0005);
    for _ in 0..80 {
        let mut key = [0u8; 32];
        key.copy_from_slice(&rng.bytes(32));
        let plain_len = rng.below(128);
        let plain = rng.bytes(plain_len);
        let sealed = seal(&key, &plain).expect("seal");
        let sealed_again = seal(&key, &plain).expect("seal again");
        assert_ne!(sealed, sealed_again, "nonce must make ciphertext fresh");
        assert_eq!(open(&key, &sealed).expect("open"), plain);
        let mut other = key;
        other[0] ^= 1;
        assert!(open(&other, &sealed).is_err());
        if !sealed.is_empty() {
            let bytes = sealed.as_bytes();
            let mut tampered = bytes.to_vec();
            let pos = rng.below(tampered.len());
            tampered[pos] = if tampered[pos] == b'A' { b'B' } else { b'A' };
            let tampered = String::from_utf8(tampered).unwrap();
            assert_ne!(
                open(&key, &tampered).ok(),
                Some(plain.clone()),
                "tampered ciphertext must not decrypt to plaintext"
            );
        }
    }
    assert!(constant_time_eq(b"", b""));
    assert!(!constant_time_eq(b"a", b"ab"));
    for _ in 0..20 {
        let a_len = rng.below(16);
        let a = rng.bytes(a_len);
        let b = a.clone();
        assert!(constant_time_eq(&a, &b));
        assert!(constant_time_eq(&b, &a));
    }
    let want_key: [u8; 32] = Sha256::digest(b"manga-reader/user-cookie/v1\0test-secret").into();
    assert_eq!(user_cookie_key("test-secret"), want_key);
}

#[test]
fn token_manager_roundtrip_and_rejects_forgeries() {
    let mut rng = Rng::new(0xc50f_0006);
    let secret = "0123456789abcdef0123456789abcdef";
    let manager = TokenManager::new(secret, "issuer", std::time::Duration::from_secs(900));
    let wrong_issuer = TokenManager::new(secret, "other", std::time::Duration::from_secs(900));
    let wrong_secret = TokenManager::new(
        "fedcba9876543210fedcba9876543210",
        "issuer",
        std::time::Duration::from_secs(900),
    );
    assert_eq!(manager.ttl_secs(), 900);
    for _ in 0..30 {
        let id = Uuid::now_v7();
        let role = if rng.bool() { "admin" } else { "user" };
        let username = format!("user-{}", rng.below(10_000));
        let (token, expires) = manager.issue(id, &username, role, 3).expect("issue");
        let claims = manager.parse(&token).expect("parse");
        assert_eq!(claims.user_id, id);
        assert_eq!(claims.username, username);
        assert_eq!(claims.role, role);
        assert_eq!(claims.token_version, 3);
        assert!(expires > Utc::now());
        assert!(wrong_issuer.parse(&token).is_none());
        assert!(wrong_secret.parse(&token).is_none());
        let mut tampered = token.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == 'A' { 'B' } else { 'A' });
        assert!(manager.parse(&tampered).is_none());
    }
    assert!(manager.parse("").is_none());
    assert!(manager.parse("not.a.jwt").is_none());
    let zero_ttl = TokenManager::new(secret, "issuer", std::time::Duration::from_secs(0));
    let (token, _) = zero_ttl
        .issue(Uuid::now_v7(), "u", "user", 0)
        .expect("issue");
    assert!(zero_ttl.parse(&token).is_none(), "exp <= iat is rejected");
}

#[test]
fn recovery_codes_and_sync_keys_are_unique_and_bound() {
    let mut rng = Rng::new(0xc50f_0007);
    for _ in 0..10 {
        let secret = format!("secret-{}", rng.next());
        let (plain, hashes) = generate_recovery_codes(&secret);
        assert_eq!(plain.len(), 10);
        assert_eq!(hashes.len(), 10);
        assert_eq!(
            plain.iter().collect::<std::collections::HashSet<_>>().len(),
            10
        );
        for (code, hash) in plain.iter().zip(&hashes) {
            assert_eq!(recovery_code_hash(&secret, code), *hash);
            assert_eq!(normalize_recovery_code(code), code.replace('-', ""));
            assert_eq!(
                normalize_recovery_code(&format!(" {} ", code)),
                code.replace('-', "")
            );
        }
        let (plain_key, hash, prefix) = generate_sync_key();
        assert!(plain_key.starts_with("mrk_"));
        assert_eq!(token_hash(&plain_key), hash);
        assert_eq!(prefix, plain_key.chars().take(12).collect::<String>());
        assert_ne!(generate_sync_key().0, plain_key);
    }
    for _ in 0..100 {
        let raw_len = rng.below(32);
        let raw = rng.ascii(raw_len, b"aZ0-_ !\t;=?");
        let normalized = normalize_recovery_code(&raw);
        assert_eq!(normalize_recovery_code(&normalized), normalized);
        assert!(normalized
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()));
    }
}

#[test]
fn internal_hosts_and_url_allowlists_hold() {
    let blocked = [
        "localhost",
        "LOCALHOST",
        "localhost.",
        "127.0.0.1",
        "10.0.0.1",
        "10.255.255.255",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.1.1",
        "169.254.169.254",
        "0.0.0.0",
        "255.255.255.255",
        "224.0.0.1",
        "::1",
        "[::1]",
        "[::ffff:127.0.0.1]",
        "[fc00::1]",
        "[fd12::1]",
        "[fe80::1]",
        "[::]",
        "[ff02::1]",
    ];
    for host in blocked {
        assert!(is_blocked_internal_host(host), "{host} must be blocked");
    }
    let public = [
        "8.8.8.8",
        "1.1.1.1",
        "172.15.255.255",
        "172.32.0.1",
        "192.169.0.1",
        "exhentai.org",
        "e-hentai.org",
        "cdn.hath.network",
        "[2606:4700:4700::1111]",
        "[::ffff:8.8.8.8]",
    ];
    for host in public {
        assert!(!is_blocked_internal_host(host), "{host} must be allowed");
    }

    for url in [
        "https://exhentai.org/g/1/tok/",
        "https://e-hentai.org/s/abc/1-1",
        "https://exhentai.org/",
    ] {
        assert!(validate_page_url(url).is_ok(), "{url}");
        assert!(validate_page_thumbnail_url(url).is_ok(), "{url}");
        assert!(validate_upstream_url(url).is_ok(), "{url}");
    }
    for url in [
        "http://exhentai.org/",
        "https://evil.com/",
        "https://exhentai.org.evil.com/",
        "https://localhost/",
        "https://127.0.0.1/",
        "https://[::1]/",
        "not-a-url",
    ] {
        assert!(validate_page_url(url).is_err(), "{url}");
    }
    for url in [
        "https://s.exhentai.org/w/a.webp",
        "https://ehgt.org/t.jpg",
        "https://ul.e-hentai.org/x.png",
    ] {
        assert!(validate_thumbnail_url(url).is_ok(), "{url}");
    }
    for url in [
        "https://i.exhentai.org/w/a.webp",
        "https://s.exhentai.org.evil.com/a.webp",
        "http://ehgt.org/t.jpg",
        "https://evil.com/a.jpg",
    ] {
        assert!(validate_thumbnail_url(url).is_err(), "{url}");
    }
    for url in [
        "https://cdn.hath.network/a/b.webp",
        "https://hath.network/a",
        "https://a.b.e-hentai.org/x",
        "https://ehgt.org/x",
    ] {
        assert!(validate_page_thumbnail_url(url).is_ok(), "{url}");
    }
    for url in [
        "https://nothath.network/a",
        "https://hath.network.evil.com/a",
        "https://evile-hentai.org/a",
        "https://localhost/a",
    ] {
        assert!(validate_page_thumbnail_url(url).is_err(), "{url}");
    }
}

#[test]
fn safe_image_content_type_blocks_active_content() {
    for header in [
        "text/html",
        "text/html; charset=utf-8",
        "IMAGE/SVG+XML",
        "application/xhtml+xml",
        "text/javascript",
    ] {
        assert!(is_dangerous_content_type(header));
        assert!(
            safe_image_content_type(header, &[0x89, b'P', b'N', b'G', 13, 10, 26, 10]).is_err()
        );
    }
    for sniff in [
        b"<html><body>".as_slice(),
        b"  <!DOCTYPE html>".as_slice(),
        b"<script>alert(1)</script>".as_slice(),
        b"<svg xmlns='http://www.w3.org/2000/svg'>".as_slice(),
        b"<?xml version='1.0'?><svg>".as_slice(),
    ] {
        assert!(safe_image_content_type("image/png", sniff).is_err());
        assert!(safe_image_content_type("application/octet-stream", sniff).is_err());
    }
    assert_eq!(
        safe_image_content_type(
            "application/octet-stream",
            &[0x89, b'P', b'N', b'G', 13, 10, 26, 10]
        )
        .expect("png sniff"),
        "image/png"
    );
    assert_eq!(
        safe_image_content_type("image/jpeg", &[0xff, 0xd8, 0xff, 0xe0]).expect("jpeg header"),
        "image/jpeg"
    );
    assert!(safe_image_content_type("application/octet-stream", b"plain text").is_err());
    assert_eq!(
        safe_image_content_type("", b"RIFF\x00\x00\x00\x00WEBP").expect("webp magic"),
        "image/webp"
    );
}

#[test]
fn classify_page_distinguishes_text_scripts_and_ip_ban_markers() {
    let marker = "This IP address has been temporarily banned";
    assert_eq!(classify_page(b""), PageClass::SadPanda);
    assert_eq!(classify_page(b"<html></html>"), PageClass::SadPanda);
    assert_eq!(
        classify_page(b"<html><script></script></html>"),
        PageClass::SadPanda
    );
    assert_eq!(classify_page(b"<!-- hidden -->"), PageClass::SadPanda);
    assert_eq!(
        classify_page(b"<html><body>hello</body></html>"),
        PageClass::Ok
    );
    assert_eq!(
        classify_page(format!("<html><body>{marker}</body></html>").as_bytes()),
        PageClass::IPBanned
    );
    assert_eq!(
        classify_page(format!("<html><body><!-- {marker} -->ok</body></html>").as_bytes()),
        PageClass::Ok
    );
    assert_eq!(
        classify_page(
            format!("<html><body><script>\"{marker}\"</script>ok</body></html>").as_bytes()
        ),
        PageClass::Ok
    );
    assert_eq!(
        classify_page(format!("<html><body><style>{marker}</style>ok</body></html>").as_bytes()),
        PageClass::Ok
    );
    assert_eq!(
        classify_page(format!("<html><body>ok</body>{marker}</html>").as_bytes()),
        PageClass::Ok,
        "marker outside body text is not an IP ban page"
    );
    let mut rng = Rng::new(0xc50f_0008);
    for _ in 0..100 {
        let text_len = 1 + rng.below(20);
        let text = rng.ascii(text_len, b"abcdefghijklmnopqrstuvwxyz ");
        let doc = format!("<html><body><div>{text}</div></body></html>");
        assert_eq!(classify_page(doc.as_bytes()), PageClass::Ok);
        let banned = format!("<html><body><div>{text} {marker}</div></body></html>");
        assert_eq!(classify_page(banned.as_bytes()), PageClass::IPBanned);
    }
}

#[test]
fn auth_helpers_are_deterministic_on_valid_inputs() {
    assert_eq!(site_base_url("e-hentai"), "https://e-hentai.org");
    assert_eq!(site_base_url("exhentai"), "https://exhentai.org");
    assert_eq!(
        gallery_url_at("https://exhentai.org", "123", "tok"),
        "https://exhentai.org/g/123/tok/"
    );
    assert_eq!(
        parse_gallery_url("https://exhentai.org/g/42/abcdef/"),
        (
            "exhentai.org".to_string(),
            "42".to_string(),
            "abcdef".to_string()
        )
    );
    assert_eq!(
        page_url_gallery_id("https://exhentai.org/s/abc/123-4"),
        Some(123)
    );
    let stars = parse_stars("4.5");
    assert!((0.0..=5.0).contains(&stars));
    let opts = SearchOptions {
        keyword: "k".to_string(),
        categories: vec!["doujinshi".to_string()],
        tags: vec!["female:yuri".to_string()],
        min_pages: Some(1),
        max_pages: Some(50),
        min_rating: Some(4),
        has_torrent: true,
        include_expunged: false,
        disable_language_filter: false,
        disable_uploader_filter: false,
        disable_tag_filter: false,
    };
    let q = build_search_query("tag", &["manga".to_string()], Some(&opts));
    assert!(!q.is_empty());
    let permanent = [
        ExError::IPBanned,
        ExError::SadPanda,
        ExError::ImageTooLarge,
        ExError::HttpStatus(400),
        ExError::HttpStatus(404),
        ExError::HttpStatus(499),
    ];
    for err in permanent {
        assert!(is_permanent_upstream_error(&err));
    }
    for err in [
        ExError::HttpStatus(500),
        ExError::HttpStatus(408),
        ExError::RequestFailed("x".into()),
        ExError::ParsingFailed("x".into()),
        ExError::ApiError("x".into()),
        ExError::NoMetadata,
        ExError::NotFound,
    ] {
        assert!(!is_permanent_upstream_error(&err));
    }
}

#[test]
fn torrent_filenames_cannot_escape_or_empty() {
    let mut rng = Rng::new(0xc50f_0009);
    let alphabet = b"abcXYZ012 ./\\\"\r\n\t:*?<>|";
    for _ in 0..200 {
        let name_len = rng.below(40);
        let name = rng.ascii(name_len, alphabet);
        let gtid_len = 1 + rng.below(10);
        let gtid = rng.ascii(gtid_len, b"abc012_-");
        let filename = torrent_filename(&name, &gtid);
        assert!(filename.ends_with(".torrent"));
        assert!(!filename.is_empty());
        assert!(!filename.contains(['/', '\\', '"', '\r', '\n', '\t']));
        assert_eq!(torrent_filename(&filename, &gtid), filename);
    }
    assert_eq!(torrent_filename("", "g1"), "torrent-g1.torrent");
    assert_eq!(torrent_filename("a.torrent", "g1"), "a.torrent");
}

#[test]
fn prefill_names_and_headers_are_single_segment_and_safe() {
    let mut rng = Rng::new(0xc50f_000a);
    let alphabet: Vec<char> = "abcXYZ019 .-_\"/\\*?<>|:\r\n\u{7f}漫画".chars().collect();
    for _ in 0..200 {
        let title: String = (0..rng.below(150))
            .map(|_| alphabet[rng.below(alphabet.len())])
            .collect();
        let name = prefill_zip_filename(&title);
        assert!(!name.is_empty());
        assert!(name.chars().count() <= 100);
        assert_eq!(name, name.trim());
        assert!(!name.contains(['"', '\\', '<', '>', ':', '|', '?', '*', '/']));
        assert!(name
            .chars()
            .all(|c| (c as u32) >= 0x20 && (c as u32) != 0x7f));
        assert!(!name.contains("  "));
        let user = Uuid::now_v7();
        let job = Uuid::now_v7();
        let key = prefill_archive_key(user, job, &title);
        assert_eq!(key, format!("{user}/{job}/{name}.zip"));
        let ascii = ascii_fallback(&title);
        assert!(!ascii.is_empty());
        assert!(ascii
            .chars()
            .all(|c| (0x20..0x7f).contains(&(c as u32)) && c != '"' && c != '\\'));
        let escaped = rfc5987_escape(&title);
        assert!(escaped
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~%".contains(&b)));
        let disposition = zip_content_disposition(&title);
        assert!(disposition.starts_with("attachment; filename=\""));
        assert!(disposition.contains("filename*=UTF-8''"));
        assert!(!disposition.contains('\r'));
        assert!(!disposition.contains('\n'));
    }
}

#[test]
fn cookie_and_config_parsing_is_idempotent() {
    let mut rng = Rng::new(0xc50f_000b);
    let alphabet = b"abcXYZ019;,'\" \t=_-";
    for _ in 0..500 {
        let raw_len = rng.below(40);
        let raw = rng.ascii(raw_len, alphabet);
        let once = normalize_cookie_value(&raw);
        assert_eq!(normalize_cookie_value(&once), once);
        let parsed = parse_cookie_string(&raw);
        assert_eq!(parse_cookie_string(&parsed.encode()), parsed);
    }
    let raw = "ipb_member_id=123; ipb_pass_hash=abc==; igneous=xyz; sk=ignored; uconfig=ignored";
    let cfg = parse_cookie_string(raw);
    assert_eq!(cfg.ipb_member_id, "123");
    assert_eq!(cfg.ipb_pass_hash, "abc==");
    assert_eq!(cfg.igneous, "xyz");
    assert_eq!(
        cfg.encode(),
        "ipb_member_id=123; ipb_pass_hash=abc==; igneous=xyz"
    );
    assert!(cfg.is_valid());
    assert!(!CookieConfig::default().is_valid());
    let merged = cfg.merged_with(&CookieConfig {
        ipb_member_id: "999".into(),
        ipb_pass_hash: String::new(),
        igneous: String::new(),
    });
    assert_eq!(merged.ipb_member_id, "999");
    assert_eq!(merged.ipb_pass_hash, "abc==");
    assert_eq!(merged.igneous, "xyz");
    for (site, want) in [
        ("", "e-hentai"),
        ("e-hentai", "e-hentai"),
        ("EHENTAI", "e-hentai"),
        (" exhentai ", "exhentai"),
    ] {
        assert_eq!(normalize_site(site).as_deref(), Ok(want));
    }
    assert!(normalize_site("nhentai").is_err());

    let cfg = Config {
        trusted_proxies: vec!["10.0.0.0/8".parse().unwrap()],
        ..Config::default()
    };
    let peer: std::net::IpAddr = "10.1.2.3".parse().unwrap();
    let outside: std::net::IpAddr = "203.0.113.9".parse().unwrap();
    assert_eq!(
        cfg.client_ip(peer, Some("198.51.100.7, 10.1.2.3")),
        "198.51.100.7".parse::<std::net::IpAddr>().unwrap()
    );
    assert_eq!(cfg.client_ip(peer, Some("not-an-ip")), peer);
    assert_eq!(cfg.client_ip(peer, None), peer);
    assert_eq!(cfg.client_ip(outside, Some("198.51.100.7")), outside);

    for (raw, want) in [
        ("0", 0.0),
        ("1h", 3600.0),
        ("1h30m", 5400.0),
        ("2.5s", 2.5),
        ("500ms", 0.5),
        ("1us", 1e-6),
    ] {
        let d = parse_go_duration(raw).expect("duration");
        assert!((d.as_secs_f64() - want).abs() < 1e-6, "{raw} => {d:?}");
    }
    assert_eq!(
        parse_go_duration("-1s").expect("negative clamps"),
        std::time::Duration::ZERO
    );
    for bad in ["", "s", "1x", "1.2.3s", "abc"] {
        assert!(parse_go_duration(bad).is_err(), "{bad}");
    }
}

#[test]
fn category_mapping_and_tag_parsing_preserve_wire_values() {
    let known_outputs = [
        "doujinshi",
        "manga",
        "artistcg",
        "gamecg",
        "western",
        "image-set",
        "cosplay",
        "asianporn",
        "non-h",
        "misc",
        "other",
    ];
    let inputs = [
        "",
        " doujinshi ",
        "MANGA",
        "Artist CG",
        "Image Set",
        "unknown",
        " artwork ",
        "NON-H",
        "Miscellaneous",
        "game cg",
        "Cosplay",
    ];
    for raw in inputs {
        let mapped = map_category(raw);
        assert!(
            known_outputs.contains(&mapped.as_str()),
            "{raw} => {mapped}"
        );
        assert_eq!(mapped, map_category(&raw.to_ascii_uppercase()));
        assert_eq!(mapped, map_category(&format!("  {raw}\t")));
    }
    let mut rng = Rng::new(0xc50f_000c);
    let alphabet = b"abcXYZ:012  ";
    for _ in 0..200 {
        let items: Vec<String> = (0..rng.below(8))
            .map(|_| {
                let len = rng.below(20);
                rng.ascii(len, alphabet)
            })
            .collect();
        let parsed = parse_tags(&items);
        let nonempty: Vec<&String> = items.iter().filter(|item| !item.is_empty()).collect();
        assert_eq!(parsed.len(), nonempty.len());
        for (tag, raw) in parsed.iter().zip(nonempty) {
            if let Some((ns, name)) = raw.split_once(':') {
                assert_eq!(
                    tag,
                    &Tag {
                        namespace: ns.to_string(),
                        name: name.to_string()
                    }
                );
            } else {
                assert_eq!(
                    tag,
                    &Tag {
                        namespace: String::new(),
                        name: raw.clone()
                    }
                );
            }
        }
    }
    assert_eq!(
        parse_tags(&["female:yuri".to_string()]),
        vec![Tag {
            namespace: "female".into(),
            name: "yuri".into()
        }]
    );
    assert_eq!(parse_tags(&["".to_string()]), Vec::<Tag>::new());
}

fn temp_db_path(name: &str) -> String {
    std::env::temp_dir()
        .join(format!("manga-prop-{name}-{}.db", Uuid::new_v4()))
        .to_string_lossy()
        .to_string()
}

async fn temp_db(name: &str) -> manga_reader::db::Db {
    let path = temp_db_path(name);
    manga_reader::db::Db::new("sqlite", &path)
        .await
        .expect("open temp sqlite db")
}

#[tokio::test]
async fn sql_placeholder_translation_preserves_order() {
    use manga_reader::db::Db;
    let db = temp_db("sql-transform").await;
    let pg = Db {
        pool: db.pool.clone(),
        pg: true,
    };
    assert_eq!(
        pg.sql("SELECT ?, ?, ? FROM t WHERE a = ?"),
        "SELECT $1, $2, $3 FROM t WHERE a = $4"
    );
    assert_eq!(pg.sql("SELECT 1"), "SELECT 1");
    assert_eq!(pg.sql("SELECT ?, ?"), "SELECT $1, $2");
    assert_eq!(
        db.sql("SELECT CAST(? AS TIMESTAMPTZ), CAST(? AS JSONB), CAST(? AS TEXT), ?"),
        "SELECT ?, ?, ?, ?"
    );
    assert_eq!(db.sql("SELECT 1"), "SELECT 1");
}

#[tokio::test]
async fn gallery_cache_merge_never_blanks_or_shrinks_sparse_geometry() {
    use manga_reader::gallerycache::{
        get, get_many, replace_pages, replace_thumbnails, upsert_meta, upsert_thumbnails,
    };
    use manga_reader::models::{GalleryPageThumb, GallerySnapshot, Tag};

    let db = temp_db("gallery-merge").await;
    let full = GallerySnapshot {
        title: "Title".into(),
        title_jpn: "タイトル".into(),
        category: "manga".into(),
        thumbnail: "https://ehgt.org/t.jpg".into(),
        page_count: 3,
        rating: 4.5,
        rating_count: 7,
        uploader: "up".into(),
        posted: "1700000000".into(),
        posted_at: None,
        language: "english".into(),
        translated: true,
        file_size: "10 MiB".into(),
        favorited: 2,
        expunged: false,
        tags: vec![Tag {
            namespace: "female".into(),
            name: "yuri".into(),
        }],
    };
    upsert_meta(&db, 10, "tok", &full, false)
        .await
        .expect("seed");
    upsert_meta(&db, 10, "tok", &GallerySnapshot::default(), true)
        .await
        .expect("empty merge");
    let row = get(&db, 10, "tok").await.unwrap().unwrap();
    assert_eq!(row.title, "Title");
    assert_eq!(row.page_count, 3);
    assert_eq!(row.rating, 4.5);
    assert!(row.translated);
    assert!(row.details_fetched_at.is_some());

    let partial = GallerySnapshot {
        title: "New Title".into(),
        rating: 5.0,
        ..GallerySnapshot::default()
    };
    upsert_meta(&db, 10, "tok", &partial, false)
        .await
        .expect("partial merge");
    let row = get(&db, 10, "tok").await.unwrap().unwrap();
    assert_eq!(row.title, "New Title");
    assert_eq!(row.rating, 5.0);
    assert_eq!(row.thumbnail, "https://ehgt.org/t.jpg");
    assert_eq!(row.page_count, 3);

    replace_pages(&db, 10, "tok", &["u1".into(), "u2".into(), "u3".into()])
        .await
        .expect("pages");
    let thumb = |x: i64, url: &str| GalleryPageThumb {
        sprite_url: url.into(),
        x,
        y: 0,
        width: 10,
        height: 10,
    };
    let mut sparse = vec![GalleryPageThumb::default(); 3];
    sparse[2] = thumb(2, "s3");
    upsert_thumbnails(&db, 10, "tok", &sparse)
        .await
        .expect("sparse");
    let row = get(&db, 10, "tok").await.unwrap().unwrap();
    assert_eq!(row.thumbnails.len(), 3);
    assert!(row.thumbnails[0].sprite_url.is_empty());
    assert_eq!(row.thumbnails[2].sprite_url, "s3");

    let empty_thumbs = vec![GalleryPageThumb::default(); 3];
    upsert_thumbnails(&db, 10, "tok", &empty_thumbs)
        .await
        .expect("empty update");
    let row = get(&db, 10, "tok").await.unwrap().unwrap();
    assert_eq!(row.thumbnails[2].sprite_url, "s3");

    upsert_thumbnails(
        &db,
        10,
        "tok",
        &[
            thumb(0, "s1"),
            thumb(1, "s2"),
            thumb(2, "s3-new"),
            thumb(3, "s4-overflow"),
        ],
    )
    .await
    .expect("bounded merge");
    let row = get(&db, 10, "tok").await.unwrap().unwrap();
    assert_eq!(row.thumbnails.len(), 3);
    assert_eq!(row.thumbnails[0].sprite_url, "s1");
    assert_eq!(row.thumbnails[1].sprite_url, "s2");
    assert_eq!(row.thumbnails[2].sprite_url, "s3-new");

    replace_pages(&db, 10, "tok", &["only".into()])
        .await
        .expect("shrink pages");
    replace_thumbnails(&db, 10, "tok", &[thumb(0, "fresh")])
        .await
        .expect("shrink thumbs");
    let row = get(&db, 10, "tok").await.unwrap().unwrap();
    assert_eq!(row.pages.len(), 1);
    assert_eq!(row.thumbnails.len(), 1);
    assert_eq!(row.thumbnails[0].sprite_url, "fresh");

    // Seed extra rows for get_many provenance/lookup checks.
    upsert_meta(
        &db,
        20,
        "a",
        &GallerySnapshot {
            title: "A".into(),
            ..GallerySnapshot::default()
        },
        false,
    )
    .await
    .unwrap();
    upsert_meta(
        &db,
        20,
        "b",
        &GallerySnapshot {
            title: "B".into(),
            ..GallerySnapshot::default()
        },
        false,
    )
    .await
    .unwrap();
    let refs = vec![
        (20, "a".to_string()),
        (20, "a".to_string()),
        (20, "b".to_string()),
        (20, "missing".to_string()),
        (99, "none".to_string()),
    ];
    let found = get_many(&db, &refs).await.expect("get_many");
    assert_eq!(found.len(), 2);
    assert!(found.iter().any(|r| r.gallery_id == 20 && r.token == "a"));
    assert!(found.iter().any(|r| r.gallery_id == 20 && r.token == "b"));
}

#[tokio::test]
async fn gallery_cache_first_write_survives_concurrency() {
    use manga_reader::db::Db;
    use manga_reader::gallerycache::{get, upsert_meta};
    use manga_reader::models::GallerySnapshot;

    let path = temp_db_path("gallery-concurrent");
    let mut dbs = Vec::new();
    for _ in 0..4 {
        dbs.push(Db::new("sqlite", &path).await.expect("connect"));
    }
    let mut handles = Vec::new();
    for worker in 0..8 {
        let db = dbs[worker % dbs.len()].clone();
        handles.push(tokio::spawn(async move {
            let snap = GallerySnapshot {
                title: format!("T{worker}"),
                ..GallerySnapshot::default()
            };
            upsert_meta(&db, 99, "ctok", &snap, worker % 2 == 0)
                .await
                .map_err(|err| format!("worker {worker}: {err}"))
        }));
    }
    for handle in handles {
        handle.await.expect("join").expect("concurrent upsert");
    }
    let row = get(&dbs[0], 99, "ctok")
        .await
        .expect("read")
        .expect("row exists");
    assert!(row.title.starts_with('T'));
    assert_eq!(row.token, "ctok");
}

#[tokio::test]
async fn sync_apply_is_lww_owner_scoped_and_skips_invalid_rows() {
    use chrono::Duration;
    use manga_reader::db::{col_i64, uuid_blob};
    use manga_reader::sync::{
        apply_changes, Change, Row, ENTITY_BOOKSHELF, ENTITY_READING_PROGRESS, OP_DELETE, OP_UPSERT,
    };

    let db = temp_db("sync-apply").await;
    let owner = Uuid::now_v7();
    let other = Uuid::now_v7();
    let base = Utc::now() - Duration::seconds(120);
    let row = Row {
        created_at: base,
        updated_at: base + Duration::seconds(10),
        ..Row::default()
    };
    let upsert = Change {
        user_id: other,
        entity: ENTITY_BOOKSHELF.to_string(),
        gallery_id: 7,
        token: "tok".to_string(),
        op: OP_UPSERT.to_string(),
        deleted_at: None,
        row: Some(row),
    };
    let (applied, skipped) = apply_changes(&db, std::slice::from_ref(&upsert), owner)
        .await
        .expect("apply upsert");
    assert_eq!((applied, skipped), (1, 0));

    let owner_count = db
        .fetch_one(
            "SELECT COUNT(*) AS n FROM bookshelf WHERE user_id = ?",
            vec![manga_reader::db::Arg::Blob(uuid_blob(owner))],
        )
        .await
        .unwrap();
    assert_eq!(col_i64(&owner_count, "n"), 1);
    let other_count = db
        .fetch_one(
            "SELECT COUNT(*) AS n FROM bookshelf WHERE user_id = ?",
            vec![manga_reader::db::Arg::Blob(uuid_blob(other))],
        )
        .await
        .unwrap();
    assert_eq!(col_i64(&other_count, "n"), 0);

    let older = Change {
        row: Some(Row {
            updated_at: base + Duration::seconds(5),
            ..Row::default()
        }),
        ..upsert.clone()
    };
    assert_eq!(
        apply_changes(&db, std::slice::from_ref(&older), owner)
            .await
            .unwrap(),
        (0, 1)
    );
    let newer = Change {
        row: Some(Row {
            updated_at: base + Duration::seconds(20),
            ..Row::default()
        }),
        ..upsert.clone()
    };
    assert_eq!(
        apply_changes(&db, std::slice::from_ref(&newer), owner)
            .await
            .unwrap(),
        (1, 0)
    );

    let stale_delete = Change {
        user_id: owner,
        op: OP_DELETE.to_string(),
        deleted_at: Some(base + Duration::seconds(15)),
        row: None,
        ..upsert.clone()
    };
    assert_eq!(
        apply_changes(&db, std::slice::from_ref(&stale_delete), owner)
            .await
            .unwrap(),
        (0, 1)
    );
    let fresh_delete = Change {
        deleted_at: Some(base + Duration::seconds(30)),
        ..stale_delete
    };
    assert_eq!(
        apply_changes(&db, std::slice::from_ref(&fresh_delete), owner)
            .await
            .unwrap(),
        (1, 0)
    );

    let invalid_progress = Change {
        user_id: owner,
        entity: ENTITY_READING_PROGRESS.to_string(),
        gallery_id: 8,
        token: "p".to_string(),
        op: OP_UPSERT.to_string(),
        deleted_at: None,
        row: Some(Row {
            current_page: 1,
            progress: 1.5,
            updated_at: base + Duration::seconds(40),
            ..Row::default()
        }),
    };
    assert_eq!(
        apply_changes(&db, std::slice::from_ref(&invalid_progress), owner)
            .await
            .unwrap(),
        (0, 1)
    );
    let unknown = Change {
        entity: "future_table".to_string(),
        ..invalid_progress
    };
    assert_eq!(
        apply_changes(&db, std::slice::from_ref(&unknown), owner)
            .await
            .unwrap(),
        (0, 1)
    );
}

#[tokio::test]
async fn sync_tombstones_latest_op_wins_and_shared_outbox_is_protected() {
    use chrono::Duration as ChronoDuration;
    use manga_reader::db::{col_i64, Arg};
    use manga_reader::sync::{
        apply_changes, max_outbox_id, prune_outbox, Change, Row, SyncService, ENTITY_BOOKSHELF,
        ENTITY_GALLERY_CACHE, OP_UPSERT,
    };

    let db = temp_db("sync-tombstone").await;
    let svc = SyncService::new(db.clone(), true, std::time::Duration::from_secs(30));
    let owner = Uuid::now_v7();
    svc.record_upsert(owner, ENTITY_BOOKSHELF, 7, "tok")
        .await
        .unwrap();
    svc.record_delete(owner, ENTITY_BOOKSHELF, 7, "tok")
        .await
        .unwrap();
    svc.record_upsert(owner, ENTITY_BOOKSHELF, 7, "tok")
        .await
        .unwrap();

    let base = Utc::now() - ChronoDuration::seconds(120);
    let older_upsert = Change {
        user_id: owner,
        entity: ENTITY_BOOKSHELF.to_string(),
        gallery_id: 7,
        token: "tok".to_string(),
        op: OP_UPSERT.to_string(),
        deleted_at: None,
        row: Some(Row {
            created_at: base,
            updated_at: base,
            ..Row::default()
        }),
    };
    assert_eq!(
        apply_changes(&db, std::slice::from_ref(&older_upsert), owner)
            .await
            .unwrap(),
        (1, 0),
        "the newest outbox op is an upsert, so it cancels the older tombstone"
    );

    svc.record_delete(owner, ENTITY_BOOKSHELF, 7, "tok")
        .await
        .unwrap();
    let stale_upsert = Change {
        row: Some(Row {
            updated_at: base + ChronoDuration::seconds(1),
            ..Row::default()
        }),
        ..older_upsert
    };
    assert_eq!(
        apply_changes(&db, std::slice::from_ref(&stale_upsert), owner)
            .await
            .unwrap(),
        (0, 1),
        "a pending tombstone outranks an older upsert"
    );

    svc.record_upsert(Uuid::nil(), ENTITY_GALLERY_CACHE, 9, "shared")
        .await
        .unwrap();
    let watermark = max_outbox_id(&db).await.unwrap();
    prune_outbox(&db, watermark, owner, false).await.unwrap();
    let count_row = db
        .fetch_one("SELECT COUNT(*) AS n FROM sync_change", vec![])
        .await
        .unwrap();
    assert_eq!(col_i64(&count_row, "n"), 1);
    let remaining = db
        .fetch_one(
            "SELECT COUNT(*) AS n FROM sync_change WHERE user_id = ?",
            vec![Arg::Blob(manga_reader::db::uuid_blob(Uuid::nil()))],
        )
        .await
        .unwrap();
    assert_eq!(col_i64(&remaining, "n"), 1);
    prune_outbox(&db, watermark, owner, true).await.unwrap();
    let count_row = db
        .fetch_one("SELECT COUNT(*) AS n FROM sync_change", vec![])
        .await
        .unwrap();
    assert_eq!(col_i64(&count_row, "n"), 0);
}

#[tokio::test]
async fn sync_export_scopes_private_rows_and_includes_shared_cache() {
    use chrono::Duration;
    use manga_reader::db::{ts_arg, uuid_blob, Arg};
    use manga_reader::gallerycache::upsert_meta;
    use manga_reader::models::GallerySnapshot;
    use manga_reader::sync::{
        export_snapshot, ENTITY_BOOKSHELF, ENTITY_GALLERY_CACHE, ENTITY_READING_PROGRESS,
    };

    let db = temp_db("sync-export").await;
    let owner = Uuid::now_v7();
    let other = Uuid::now_v7();
    let now = Utc::now();
    for (user, gid, token) in [(owner, 1i64, "own"), (other, 2, "other")] {
        db.execute(
            "INSERT INTO reading_progress (id, user_id, gallery_id, token, current_page, progress, completed, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))",
            vec![
                Arg::Blob(uuid_blob(Uuid::now_v7())),
                Arg::Blob(uuid_blob(user)),
                Arg::Int(gid),
                Arg::Text(token.to_string()),
                Arg::Int(4),
                Arg::Float(0.5),
                Arg::Bool(false),
                ts_arg(now - Duration::seconds(1)),
                ts_arg(now),
            ],
        )
        .await
        .expect("insert progress");
        db.execute(
            "INSERT INTO bookshelf (id, user_id, gallery_id, token, created_at, updated_at) VALUES (?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))",
            vec![
                Arg::Blob(uuid_blob(Uuid::now_v7())),
                Arg::Blob(uuid_blob(user)),
                Arg::Int(gid),
                Arg::Text(token.to_string()),
                ts_arg(now),
                ts_arg(now),
            ],
        )
        .await
        .expect("insert bookshelf");
    }
    upsert_meta(
        &db,
        1,
        "own",
        &GallerySnapshot {
            title: "Shared".into(),
            ..GallerySnapshot::default()
        },
        false,
    )
    .await
    .unwrap();
    let changes = export_snapshot(&db, owner).await.expect("export");
    let private: Vec<_> = changes
        .iter()
        .filter(|c| c.entity != ENTITY_GALLERY_CACHE)
        .collect();
    assert_eq!(private.len(), 2);
    assert!(private.iter().all(|c| c.user_id == owner));
    assert!(private.iter().any(|c| c.entity == ENTITY_READING_PROGRESS));
    assert!(private.iter().any(|c| c.entity == ENTITY_BOOKSHELF));
    let shared: Vec<_> = changes
        .iter()
        .filter(|c| c.entity == ENTITY_GALLERY_CACHE)
        .collect();
    assert_eq!(shared.len(), 1);
    assert!(shared[0].user_id.is_nil());
    assert_eq!(shared[0].gallery_id, 1);
}

#[test]
fn image_cache_control_headers_are_always_private() {
    for header in [
        IMMUTABLE_CACHE_CONTROL,
        LIVE_IMAGE_CACHE_CONTROL,
        THUMBNAIL_CACHE_CONTROL,
    ] {
        assert!(header.starts_with("private"), "{header}");
        assert!(!header.contains("public"), "{header}");
        assert!(!header.contains("s-maxage"), "{header}");
    }
    assert_eq!(
        IMMUTABLE_CACHE_CONTROL,
        "private, max-age=31536000, immutable"
    );
    assert_eq!(LIVE_IMAGE_CACHE_CONTROL, "private, max-age=3600");
    assert_eq!(THUMBNAIL_CACHE_CONTROL, "private, max-age=3600");
}
