//! Image validation, normalization, sizing, token estimation, and content-addressed storage.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{anyhow, bail, Context, Result};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageFormat as ImgFmt};
use serde::{Deserialize, Serialize};

use crate::crypto::{base64_encode, sha256_hex};
use crate::llm::ImageDetail;

pub const MAX_IMAGE_WIDTH: u32 = 2_000;
pub const MAX_IMAGE_HEIGHT: u32 = 2_000;
pub const MAX_IMAGE_BASE64_BYTES: usize = 4_718_592;
pub const MAX_RAW_IMAGE_READ_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_IMAGES_PER_TURN: usize = 8;
pub const ATTACHMENT_URI_PREFIX: &str = "harness-attachment://";

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    Png,
    Jpeg,
    Webp,
    Gif,
}

impl ImageFormat {
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Gif => "gif",
        }
    }

    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str()
        {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "webp" => Some(Self::Webp),
            "gif" => Some(Self::Gif),
            _ => None,
        }
    }

    pub fn from_mime(mime: &str) -> Option<Self> {
        let base = mime.split(';').next()?.trim().to_ascii_lowercase();
        match base.as_str() {
            "image/png" => Some(Self::Png),
            "image/jpeg" | "image/jpg" => Some(Self::Jpeg),
            "image/webp" => Some(Self::Webp),
            "image/gif" => Some(Self::Gif),
            _ => None,
        }
    }

    fn to_image_crate(self) -> ImgFmt {
        match self {
            Self::Png => ImgFmt::Png,
            Self::Jpeg => ImgFmt::Jpeg,
            Self::Webp => ImgFmt::WebP,
            Self::Gif => ImgFmt::Gif,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SniffedFormat {
    Supported(ImageFormat),
    Bmp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageAttachment {
    pub id: String,
    pub format: ImageFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    pub byte_len: usize,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resize_note: Option<String>,
}

impl ImageAttachment {
    pub fn attachment_uri(&self) -> String {
        match (self.width, self.height) {
            (Some(w), Some(h)) => format!(
                "{ATTACHMENT_URI_PREFIX}{}.{}?w={w}&h={h}",
                self.id,
                self.format.extension()
            ),
            _ => format!(
                "{ATTACHMENT_URI_PREFIX}{}.{}",
                self.id,
                self.format.extension()
            ),
        }
    }

    pub fn format_badge(&self) -> String {
        let dims = match (self.width, self.height) {
            (Some(w), Some(h)) => format!("{w}×{h} · "),
            _ => String::new(),
        };
        format!(
            "{} ({}{})",
            self.label,
            dims,
            format_byte_size(self.byte_len)
        )
    }
}

pub fn format_byte_size(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{} KiB", bytes.div_ceil(1024))
    } else {
        format!("{bytes} B")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedAttachmentUri<'a> {
    pub id: &'a str,
    pub format: ImageFormat,
    pub dims: Option<(u32, u32)>,
}

pub fn parse_attachment_uri(uri: &str) -> Option<(&str, ImageFormat)> {
    parse_attachment_uri_with_dims(uri).map(|p| (p.id, p.format))
}

pub fn parse_attachment_uri_with_dims(uri: &str) -> Option<ParsedAttachmentUri<'_>> {
    let rest = uri.strip_prefix(ATTACHMENT_URI_PREFIX)?;
    let (base, query) = match rest.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (rest, None),
    };
    let (id, ext) = base.rsplit_once('.')?;
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let format = ImageFormat::from_extension(ext)?;
    let dims = query.and_then(parse_wh_query);
    Some(ParsedAttachmentUri { id, format, dims })
}

fn parse_wh_query(query: &str) -> Option<(u32, u32)> {
    let mut w = None;
    let mut h = None;
    for pair in query.split('&') {
        if let Some(val) = pair.strip_prefix("w=") {
            w = val.parse::<u32>().ok();
        } else if let Some(val) = pair.strip_prefix("h=") {
            h = val.parse::<u32>().ok();
        }
    }
    match (w, h) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some((w, h)),
        _ => None,
    }
}

pub fn sniff_image_format(bytes: &[u8]) -> Result<SniffedFormat> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.starts_with(PNG_SIG) {
        if !is_valid_static_png(bytes) {
            bail!("animated or malformed PNG images are not supported");
        }
        return Ok(SniffedFormat::Supported(ImageFormat::Png));
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        if bytes.get(3) == Some(&0xF7) {
            bail!("lossless JPEG-LS images are not supported");
        }
        return Ok(SniffedFormat::Supported(ImageFormat::Jpeg));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Ok(SniffedFormat::Supported(ImageFormat::Gif));
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Ok(SniffedFormat::Supported(ImageFormat::Webp));
    }
    if bytes.len() >= 26 && bytes.starts_with(b"BM") && is_valid_bmp_header(bytes) {
        return Ok(SniffedFormat::Bmp);
    }
    bail!("unsupported or unrecognized image format (expected PNG, JPEG, WebP, GIF, or BMP)")
}

fn is_valid_static_png(bytes: &[u8]) -> bool {
    if bytes.len() < 16 {
        return false;
    }
    let ihdr_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if ihdr_len != 13 || &bytes[12..16] != b"IHDR" {
        return false;
    }
    let mut offset = 8usize;
    while offset + 8 <= bytes.len() {
        let len = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let kind = &bytes[offset + 4..offset + 8];
        if kind == b"acTL" {
            return false;
        }
        if kind == b"IDAT" {
            return true;
        }
        let Some(next) = offset.checked_add(12).and_then(|v| v.checked_add(len)) else {
            return false;
        };
        if next <= offset || next > bytes.len() {
            return false;
        }
        offset = next;
    }
    false
}

fn is_valid_bmp_header(bytes: &[u8]) -> bool {
    if bytes.len() < 26 {
        return false;
    }
    let file_size = u32::from_le_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
    let pixel_offset = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]);
    let dib_size = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
    if file_size != 0 && file_size < 26 {
        return false;
    }
    if pixel_offset < 14 + dib_size {
        return false;
    }
    if file_size != 0 && pixel_offset >= file_size {
        return false;
    }
    let (planes, bpp) = if dib_size == 12 {
        (
            u16::from_le_bytes([bytes[22], bytes[23]]),
            u16::from_le_bytes([bytes[24], bytes[25]]),
        )
    } else if (40..=124).contains(&dib_size) {
        if bytes.len() < 30 {
            return false;
        }
        (
            u16::from_le_bytes([bytes[26], bytes[27]]),
            u16::from_le_bytes([bytes[28], bytes[29]]),
        )
    } else {
        return false;
    };
    planes == 1 && matches!(bpp, 1 | 4 | 8 | 16 | 24 | 32)
}

/// Checks if `raw` looks like a supported image extension (for fast paste sniffing).
pub fn has_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ImageFormat::from_extension(e).is_some() || e.eq_ignore_ascii_case("bmp"))
}

/// Resolves a user-supplied or Finder-pasted path to an existing path if possible,
/// handling `~/` expansion, `file://` URLs, shell escapes, and macOS screenshot
/// narrow no-break spaces (`\u{202F}`).
pub fn resolve_image_path(raw: &str, workdir: &Path) -> Result<PathBuf> {
    if raw.chars().any(|c| c.is_control() && c != '\t') {
        bail!("image path contains control characters");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("image path is empty");
    }

    let cleaned = unquote_and_unescape_path(trimmed);
    let expanded = expand_user_and_file_url(&cleaned)?;

    let candidates = path_variants(&expanded, workdir);
    for candidate in &candidates {
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }
    Ok(candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| workdir.join(expanded)))
}

fn unquote_and_unescape_path(trimmed: &str) -> String {
    if trimmed.len() >= 2
        && ((trimmed.starts_with('\'') && trimmed.ends_with('\''))
            || (trimmed.starts_with('"') && trimmed.ends_with('"')))
    {
        return trimmed[1..trimmed.len() - 1].to_string();
    }
    if !trimmed.contains('\\') {
        return trimmed.to_string();
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(&next) = chars.peek() {
                if matches!(
                    next,
                    ' ' | '\\' | '\'' | '"' | '(' | ')' | '[' | ']' | '&' | ';' | '$' | '!' | '#'
                ) {
                    out.push(next);
                    chars.next();
                    continue;
                }
            }
        }
        out.push(ch);
    }
    out
}

fn expand_user_and_file_url(path: &str) -> Result<String> {
    if let Some(rest) = path.strip_prefix("file://") {
        let stripped = rest.strip_prefix("localhost").unwrap_or(rest);
        return Ok(percent_decode(stripped));
    }
    if path == "~" {
        if let Some(home) = std::env::var_os("HOME") {
            return Ok(PathBuf::from(home).to_string_lossy().into_owned());
        }
    } else if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return Ok(PathBuf::from(home)
                .join(rest)
                .to_string_lossy()
                .into_owned());
        }
    }
    Ok(path.to_string())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn path_variants(raw: &str, workdir: &Path) -> Vec<PathBuf> {
    let mut spellings = Vec::with_capacity(6);
    spellings.push(raw.to_string());

    // macOS screenshot filenames insert U+202F before AM/PM.
    for marker in [" AM.", " PM.", " am.", " pm."] {
        if raw.contains(marker) {
            let narrow = format!("\u{202F}{}", &marker[1..]);
            spellings.push(raw.replace(marker, &narrow));
        }
    }
    let normalized_spaces = raw.replace(['\u{00A0}', '\u{202F}', '\u{205F}', '\u{3000}'], " ");
    if normalized_spaces != raw {
        spellings.push(normalized_spaces);
    }
    if raw.contains('\'') {
        spellings.push(raw.replace('\'', "\u{2019}"));
    }

    let mut out = Vec::new();
    for s in spellings {
        let p = PathBuf::from(&s);
        let abs = if p.is_absolute() { p } else { workdir.join(p) };
        if !out.contains(&abs) {
            out.push(abs);
        }
    }
    out
}

/// Estimates vision token cost using OpenAI's tile formula.
pub fn estimate_image_tokens(width: Option<u32>, height: Option<u32>, detail: ImageDetail) -> u64 {
    if detail == ImageDetail::Low {
        return 85;
    }
    let (Some(mut w), Some(mut h)) = (width, height) else {
        return 1_105;
    };
    if w == 0 || h == 0 {
        return 1_105;
    }
    let max_dim = w.max(h);
    if max_dim > 2048 {
        let scale = 2048.0 / max_dim as f64;
        w = ((w as f64 * scale).round() as u32).max(1);
        h = ((h as f64 * scale).round() as u32).max(1);
    }
    let min_dim = w.min(h);
    if min_dim > 768 {
        let scale = 768.0 / min_dim as f64;
        w = ((w as f64 * scale).round() as u32).max(1);
        h = ((h as f64 * scale).round() as u32).max(1);
    }
    let tiles_x = u64::from(w.div_ceil(512));
    let tiles_y = u64::from(h.div_ceil(512));
    85 + 170 * tiles_x * tiles_y
}

#[derive(Debug, Clone)]
pub struct AttachmentStore {
    dir: PathBuf,
}

impl AttachmentStore {
    pub fn global() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("HOME environment variable is not set"))?;
        Ok(Self {
            dir: home.join(".harness").join("attachments"),
        })
    }

    pub fn in_dir(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn ingest_file(&self, raw_path: &Path, workdir: &Path) -> Result<ImageAttachment> {
        let raw_str = raw_path.to_string_lossy();
        let resolved = resolve_image_path(&raw_str, workdir)?;
        let meta = fs::metadata(&resolved)
            .with_context(|| format!("Cannot access image file {}", resolved.display()))?;
        if !meta.is_file() {
            bail!("{} is not a regular file", resolved.display());
        }
        if meta.len() == 0 {
            bail!("Image file {} is empty", resolved.display());
        }
        if meta.len() > MAX_RAW_IMAGE_READ_BYTES {
            bail!(
                "Image file {} ({}) exceeds {} MiB read limit",
                resolved.display(),
                format_byte_size(meta.len() as usize),
                MAX_RAW_IMAGE_READ_BYTES / (1024 * 1024)
            );
        }
        let bytes = fs::read(&resolved)
            .with_context(|| format!("Failed to read image file {}", resolved.display()))?;
        let label = resolved
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "image".to_string());
        self.ingest_bytes(&bytes, &label)
    }

    pub fn ingest_bytes(&self, bytes: &[u8], label: &str) -> Result<ImageAttachment> {
        if bytes.is_empty() {
            bail!("Image '{label}' is empty");
        }
        let sniffed = sniff_image_format(bytes)?;
        let img_fmt = match sniffed {
            SniffedFormat::Supported(f) => f.to_image_crate(),
            SniffedFormat::Bmp => ImgFmt::Bmp,
        };
        let decoded = image::load_from_memory_with_format(bytes, img_fmt)
            .with_context(|| format!("Failed to decode image '{label}'"))?;
        let (orig_w, orig_h) = decoded.dimensions();
        if orig_w == 0 || orig_h == 0 {
            bail!("Image '{label}' has zero dimensions");
        }

        let b64_len = bytes.len().div_ceil(3) * 4;
        let normalized = match sniffed {
            SniffedFormat::Supported(format)
                if orig_w <= MAX_IMAGE_WIDTH
                    && orig_h <= MAX_IMAGE_HEIGHT
                    && b64_len <= MAX_IMAGE_BASE64_BYTES =>
            {
                NormalizedImage {
                    bytes: bytes.to_vec(),
                    format,
                    width: orig_w,
                    height: orig_h,
                    resize_note: None,
                }
            }
            _ => normalize_and_resize(&decoded, orig_w, orig_h, label)?,
        };
        let NormalizedImage {
            bytes: final_bytes,
            format: final_fmt,
            width,
            height,
            resize_note,
        } = normalized;

        let id = sha256_hex(&final_bytes);
        let stored_path = self.blob_path(&id, final_fmt);
        if !stored_path.exists() {
            fs::create_dir_all(&self.dir).with_context(|| {
                format!("Failed to create attachments dir {}", self.dir.display())
            })?;
            let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let tmp = self.dir.join(format!(
                "{id}.{}.tmp.{}.{seq}",
                final_fmt.extension(),
                std::process::id()
            ));
            fs::write(&tmp, &final_bytes)
                .with_context(|| format!("Failed to write attachment {}", tmp.display()))?;
            if let Err(err) = fs::rename(&tmp, &stored_path) {
                let _ = fs::remove_file(&tmp);
                return Err(err).with_context(|| {
                    format!("Failed to commit attachment {}", stored_path.display())
                });
            }
        }

        Ok(ImageAttachment {
            id,
            format: final_fmt,
            width: Some(width),
            height: Some(height),
            byte_len: final_bytes.len(),
            label: sanitize_label(label),
            resize_note,
        })
    }

    pub fn read_bytes(&self, id: &str, format: ImageFormat) -> Result<Vec<u8>> {
        let path = self.blob_path(id, format);
        fs::read(&path).with_context(|| format!("Missing image attachment {}", path.display()))
    }

    pub fn to_data_url(&self, id: &str, format: ImageFormat) -> Result<String> {
        let bytes = self.read_bytes(id, format)?;
        Ok(format!(
            "data:{};base64,{}",
            format.mime_type(),
            base64_encode(&bytes)
        ))
    }

    fn blob_path(&self, id: &str, format: ImageFormat) -> PathBuf {
        self.dir.join(format!("{id}.{}", format.extension()))
    }
}

fn sanitize_label(label: &str) -> String {
    let cleaned: String = label.chars().filter(|c| !c.is_control()).take(80).collect();
    if cleaned.is_empty() {
        "image".to_string()
    } else {
        cleaned
    }
}

struct NormalizedImage {
    bytes: Vec<u8>,
    format: ImageFormat,
    width: u32,
    height: u32,
    resize_note: Option<String>,
}

fn normalize_and_resize(
    img: &DynamicImage,
    orig_w: u32,
    orig_h: u32,
    label: &str,
) -> Result<NormalizedImage> {
    let (mut target_w, mut target_h) =
        fit_dimensions(orig_w, orig_h, MAX_IMAGE_WIDTH, MAX_IMAGE_HEIGHT);
    const JPEG_QUALITIES: &[u8] = &[80, 70, 55, 40];

    loop {
        let resized = if target_w == orig_w && target_h == orig_h {
            std::borrow::Cow::Borrowed(img)
        } else {
            std::borrow::Cow::Owned(img.resize_exact(target_w, target_h, FilterType::Lanczos3))
        };

        let png_bytes = encode_png(&resized).ok();
        let jpeg_80 = encode_jpeg(&resized, JPEG_QUALITIES[0]).ok();

        let mut candidates: Vec<(Vec<u8>, ImageFormat)> = Vec::new();
        match (png_bytes, jpeg_80) {
            (Some(p), Some(j)) if j.len() < p.len() => {
                candidates.push((j, ImageFormat::Jpeg));
                candidates.push((p, ImageFormat::Png));
            }
            (Some(p), Some(j)) => {
                candidates.push((p, ImageFormat::Png));
                candidates.push((j, ImageFormat::Jpeg));
            }
            (Some(p), None) => candidates.push((p, ImageFormat::Png)),
            (None, Some(j)) => candidates.push((j, ImageFormat::Jpeg)),
            (None, None) => {}
        }
        for &q in &JPEG_QUALITIES[1..] {
            if let Ok(j) = encode_jpeg(&resized, q) {
                candidates.push((j, ImageFormat::Jpeg));
            }
        }

        for (bytes, fmt) in candidates {
            if bytes.len().div_ceil(3) * 4 <= MAX_IMAGE_BASE64_BYTES {
                let note = if target_w != orig_w || target_h != orig_h {
                    let scale = orig_w as f64 / target_w.max(1) as f64;
                    Some(format!(
                        "[Image '{label}': original {orig_w}x{orig_h}, displayed at {target_w}x{target_h}. Multiply coordinates by {scale:.2} to map to original image.]"
                    ))
                } else {
                    None
                };
                return Ok(NormalizedImage {
                    bytes,
                    format: fmt,
                    width: target_w,
                    height: target_h,
                    resize_note: note,
                });
            }
        }

        if target_w <= 1 && target_h <= 1 {
            break;
        }
        let next_w = if target_w <= 1 {
            1
        } else {
            ((target_w as f64 * 0.75).floor() as u32).max(1)
        };
        let next_h = if target_h <= 1 {
            1
        } else {
            ((target_h as f64 * 0.75).floor() as u32).max(1)
        };
        if next_w == target_w && next_h == target_h {
            break;
        }
        target_w = next_w;
        target_h = next_h;
    }

    bail!("Image '{label}' could not be compressed below the 4.5 MiB inline payload limit")
}

fn fit_dimensions(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let mut tw = w;
    let mut th = h;
    if tw > max_w {
        th = ((u64::from(th) * u64::from(max_w)) as f64 / tw as f64).round() as u32;
        tw = max_w;
    }
    if th > max_h {
        tw = ((u64::from(tw) * u64::from(max_h)) as f64 / th as f64).round() as u32;
        th = max_h;
    }
    (tw.max(1), th.max(1))
}

fn encode_png(img: &DynamicImage) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    img.write_to(&mut Cursor::new(&mut buf), ImgFmt::Png)
        .context("PNG encode failed")?;
    Ok(buf)
}

fn encode_jpeg(img: &DynamicImage, quality: u8) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let rgb = img.to_rgb8();
    let encoder = JpegEncoder::new_with_quality(&mut buf, quality);
    rgb.write_with_encoder(encoder)
        .context("JPEG encode failed")?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};

    fn make_png(width: u32, height: u32) -> Vec<u8> {
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_fn(width, height, |x, y| {
            Rgba([(x % 255) as u8, (y % 255) as u8, 128, 255])
        });
        let mut buf = Vec::new();
        DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut buf), ImgFmt::Png)
            .unwrap_or_else(|e| panic!("encode png: {e}"));
        buf
    }

    fn make_bmp(width: u32, height: u32) -> Vec<u8> {
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_fn(width, height, |_, _| Rgba([10, 20, 30, 255]));
        let mut buf = Vec::new();
        DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut buf), ImgFmt::Bmp)
            .unwrap_or_else(|e| panic!("encode bmp: {e}"));
        buf
    }

    #[test]
    fn sniffs_formats_and_rejects_apng_and_text() {
        let png = make_png(4, 4);
        assert_eq!(
            sniff_image_format(&png).ok(),
            Some(SniffedFormat::Supported(ImageFormat::Png))
        );

        let bmp = make_bmp(4, 4);
        assert_eq!(sniff_image_format(&bmp).ok(), Some(SniffedFormat::Bmp));

        // Inject acTL chunk before IDAT to simulate APNG.
        let mut apng = png[..33].to_vec();
        apng.extend_from_slice(&8u32.to_be_bytes());
        apng.extend_from_slice(b"acTL");
        apng.extend_from_slice(&[0; 8]);
        apng.extend_from_slice(&[0; 4]);
        assert!(sniff_image_format(&apng).is_err());

        assert!(sniff_image_format(b"not an image").is_err());
    }

    #[test]
    fn store_ingests_deduplicates_converts_bmp_and_hydrates_data_url() {
        let dir = std::env::temp_dir().join(format!("harness_img_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = AttachmentStore::in_dir(dir.clone());

        let png = make_png(32, 16);
        let a1 = store
            .ingest_bytes(&png, "sample.png")
            .unwrap_or_else(|e| panic!("ingest png: {e}"));
        let a2 = store
            .ingest_bytes(&png, "sample-copy.png")
            .unwrap_or_else(|e| panic!("ingest dup: {e}"));
        assert_eq!(a1.id, a2.id);
        assert_eq!(a1.width, Some(32));
        assert_eq!(a1.height, Some(16));
        assert_eq!(a1.format, ImageFormat::Png);
        assert!(a1.resize_note.is_none());

        let url = store
            .to_data_url(&a1.id, a1.format)
            .unwrap_or_else(|e| panic!("data url: {e}"));
        assert!(url.starts_with("data:image/png;base64,"));

        let bmp = make_bmp(10, 10);
        let converted = store
            .ingest_bytes(&bmp, "clip.bmp")
            .unwrap_or_else(|e| panic!("ingest bmp: {e}"));
        assert_eq!(converted.format, ImageFormat::Png);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn downscales_oversized_images_with_coordinate_hint() {
        let dir = std::env::temp_dir().join(format!("harness_img_resize_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = AttachmentStore::in_dir(dir.clone());

        let large = make_png(2400, 1200);
        let att = store
            .ingest_bytes(&large, "retina.png")
            .unwrap_or_else(|e| panic!("resize: {e}"));
        assert_eq!(att.width, Some(2000));
        assert_eq!(att.height, Some(1000));
        let note = att.resize_note.as_deref().unwrap_or("");
        assert!(note.contains("original 2400x1200"));
        assert!(note.contains("displayed at 2000x1000"));
        assert!(note.contains("1.20"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_macos_screenshot_narrow_nbsp_and_unescaped_paths() {
        let dir = std::env::temp_dir().join(format!("harness_img_path_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);

        let name = "Screenshot 2026-12-22 at 12.17.49\u{202F}PM.png";
        let file = dir.join(name);
        fs::write(&file, make_png(2, 2)).unwrap_or_else(|e| panic!("write: {e}"));

        // User types plain space before PM, escaped with backslash.
        let typed = format!(
            "{}/Screenshot\\ 2026-12-22\\ at\\ 12.17.49\\ PM.png",
            dir.display()
        );
        let resolved = resolve_image_path(&typed, &dir).unwrap_or_else(|e| panic!("resolve: {e}"));
        assert_eq!(resolved, file);

        assert!(resolve_image_path("/tmp/bad\x1bpath.png", &dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn estimates_vision_tokens_accurately() {
        assert_eq!(
            estimate_image_tokens(Some(4000), Some(3000), ImageDetail::Low),
            85
        );
        assert_eq!(
            estimate_image_tokens(Some(512), Some(512), ImageDetail::High),
            255
        );
        assert_eq!(
            estimate_image_tokens(Some(1024), Some(1024), ImageDetail::Auto),
            85 + 170 * 4
        );
        assert_eq!(estimate_image_tokens(None, None, ImageDetail::Auto), 1_105);
    }
}
