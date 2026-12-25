//! What a file is, and what it says about the person who made it.

use std::{
    fs::File,
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    path::Path,
};

use image::{DynamicImage, ImageDecoder, ImageReader, Limits, metadata::Orientation};

/// Images above this are stored as they are: cleaning needs them in memory.
const MAX_IN_MEMORY: u64 = 128 * 1024 * 1024;
const THUMB_EDGE: u32 = 480;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Type {
    pub kind: &'static str,
    pub mime: &'static str,
    /// None keeps the extension of the uploaded name.
    pub ext: Option<&'static str>,
}

const fn known(kind: &'static str, mime: &'static str, ext: &'static str) -> Type {
    Type {
        kind,
        mime,
        ext: Some(ext),
    }
}

/// Decides by content. The name only separates text from unknown binary, so a
/// web page renamed to .png is never served as anything a browser would run.
pub fn sniff(head: &[u8], ext: &str) -> Type {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return known("image", "image/png", "png");
    }
    if head.starts_with(b"\xff\xd8\xff") {
        return known("image", "image/jpeg", "jpg");
    }
    if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        return known("image", "image/gif", "gif");
    }
    if head.starts_with(b"RIFF") {
        match head.get(8..12) {
            Some(b"WEBP") => return known("image", "image/webp", "webp"),
            Some(b"WAVE") => return known("audio", "audio/wav", "wav"),
            _ => {}
        }
    }
    if head.get(4..8) == Some(b"ftyp") {
        return match head.get(8..12) {
            Some(b"avif" | b"avis") => known("image", "image/avif", "avif"),
            Some(b"heic" | b"heix" | b"hevc" | b"heim" | b"heis" | b"mif1" | b"msf1") => {
                known("other", "image/heic", "heic")
            }
            Some(b"qt  ") => known("video", "video/quicktime", "mov"),
            Some(b"M4A " | b"M4B ") => known("audio", "audio/mp4", "m4a"),
            _ => known("video", "video/mp4", "mp4"),
        };
    }
    if head.starts_with(b"\x1a\x45\xdf\xa3")
        && head[..head.len().min(64)].windows(4).any(|w| w == b"webm")
    {
        return known("video", "video/webm", "webm");
    }
    if head.starts_with(b"OggS") {
        return known("audio", "audio/ogg", "ogg");
    }
    if head.starts_with(b"fLaC") {
        return known("audio", "audio/flac", "flac");
    }
    if head.starts_with(b"ID3")
        || (ext == "mp3"
            && head.first() == Some(&0xff)
            && head.get(1).is_some_and(|b| b & 0xe0 == 0xe0))
    {
        return known("audio", "audio/mpeg", "mp3");
    }
    if head.starts_with(b"%PDF-") {
        return known("pdf", "application/pdf", "pdf");
    }
    if is_text(head) {
        return Type {
            kind: "text",
            mime: "text/plain; charset=utf-8",
            ext: None,
        };
    }
    Type {
        kind: "other",
        mime: "application/octet-stream",
        ext: None,
    }
}

fn is_text(head: &[u8]) -> bool {
    let valid = match std::str::from_utf8(head) {
        Ok(_) => true,
        // A character cut in half by the end of the sample.
        Err(e) => e.error_len().is_none(),
    };
    valid
        && !head
            .iter()
            .any(|b| *b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0c | 0x1b))
}

/// The extension shown in URLs: short, lowercase, and nothing but letters and digits.
pub fn url_ext(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext))
            if !stem.is_empty()
                && (1..=10).contains(&ext.len())
                && ext.bytes().all(|b| b.is_ascii_alphanumeric()) =>
        {
            ext.to_ascii_lowercase()
        }
        _ => "bin".into(),
    }
}

#[derive(Debug, Default)]
pub struct Processed {
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub has_thumb: bool,
    /// Location and similar data may still be in the file.
    pub metadata_left: bool,
}

/// Cleans the file in place and draws a thumbnail. Blocking.
pub fn process(path: &Path, thumb: &Path, ty: Type, strip: bool) -> io::Result<Processed> {
    match (ty.kind, ty.mime) {
        ("image", "image/avif") => Ok(Processed {
            metadata_left: strip,
            ..Default::default()
        }),
        ("image", _) => process_image(path, thumb, ty, strip),
        (_, "video/mp4" | "video/quicktime" | "audio/mp4") => {
            let mut file = File::options().read(true).write(true).open(path)?;
            let mut mp4 = Mp4 {
                strip,
                ..Default::default()
            };
            let end = file.metadata()?.len();
            let complete = mp4.walk(&mut file, 0, end, 0)?;
            file.sync_all()?;
            Ok(Processed {
                width: mp4.size.map(|s| s.0),
                height: mp4.size.map(|s| s.1),
                has_thumb: false,
                metadata_left: strip && !complete,
            })
        }
        (_, "image/heic") => Ok(Processed {
            metadata_left: strip,
            ..Default::default()
        }),
        _ => Ok(Processed::default()),
    }
}

fn process_image(path: &Path, thumb: &Path, ty: Type, strip: bool) -> io::Result<Processed> {
    let mut out = Processed::default();
    if std::fs::metadata(path)?.len() > MAX_IN_MEMORY {
        out.metadata_left = strip;
        return Ok(out);
    }
    let mut data = std::fs::read(path)?;
    if strip {
        let clean = match ty.mime {
            "image/jpeg" => strip_jpeg(&data),
            "image/png" => strip_png(&data),
            "image/webp" => strip_webp(&data),
            _ => Some(data.clone()),
        };
        match clean {
            Some(clean) if clean != data => {
                let mut file = File::create(path)?;
                file.write_all(&clean)?;
                file.sync_all()?;
                data = clean;
            }
            Some(_) => {}
            None => out.metadata_left = true,
        }
    }
    match draw_thumb(&data) {
        Ok((width, height, jpeg)) => {
            out.width = Some(i64::from(width));
            out.height = Some(i64::from(height));
            std::fs::write(thumb, jpeg)?;
            out.has_thumb = true;
        }
        Err(e) => tracing::info!("no thumbnail: {e}"),
    }
    Ok(out)
}

fn draw_thumb(data: &[u8]) -> image::ImageResult<(u32, u32, Vec<u8>)> {
    let mut reader = ImageReader::new(Cursor::new(data)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(30_000);
    limits.max_image_height = Some(30_000);
    limits.max_alloc = Some(768 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    let (width, height) = (image.width(), image.height());
    let small = if width.max(height) > THUMB_EDGE {
        image.thumbnail(THUMB_EDGE, THUMB_EDGE)
    } else {
        image
    };
    // JPEG has no alpha: lay transparent pixels over the page's own background.
    let mut small = small.into_rgba8();
    for p in small.pixels_mut() {
        let a = u16::from(p[3]);
        for (c, under) in [0x16u16, 0x25, 0x2c].into_iter().enumerate() {
            p[c] = ((u16::from(p[c]) * a + under * (255 - a)) / 255) as u8;
        }
        p[3] = 255;
    }
    let rgb = DynamicImage::ImageRgba8(small).into_rgb8();
    let mut jpeg = Vec::new();
    rgb.write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
        &mut jpeg, 82,
    ))?;
    Ok((width, height, jpeg))
}

fn be16(b: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_be_bytes(
        b.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn be32(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

fn le32(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// Copies the picture and drops EXIF, XMP, IPTC, comments, and anything that
/// follows the end marker (phones append whole videos there). The rotation is
/// written back, because the picture would otherwise turn on its side.
pub fn strip_jpeg(b: &[u8]) -> Option<Vec<u8>> {
    if !b.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut out = vec![0xff, 0xd8];
    let mut exif_at = 2;
    let mut orientation = 1;
    let mut i = 2;
    let mut scans = 0;
    loop {
        // A file cut short after some picture data still shows; close it.
        if i >= b.len() && scans > 0 {
            out.extend([0xff, 0xd9]);
            break;
        }
        if *b.get(i)? != 0xff {
            return None;
        }
        while *b.get(i + 1)? == 0xff {
            i += 1;
        }
        let marker = b[i + 1];
        if marker == 0xd9 {
            out.extend([0xff, 0xd9]);
            break;
        }
        let len = be16(b, i + 2)?;
        let segment = b.get(i..i + 2 + len)?;
        let body = segment.get(4..)?;
        let keep = match marker {
            0xe0 => body.starts_with(b"JFIF\0"),
            0xe1 => {
                if let Some(tiff) = body.strip_prefix(b"Exif\0\0") {
                    orientation = tiff_orientation(tiff).unwrap_or(1);
                }
                false
            }
            0xe2 => body.starts_with(b"ICC_PROFILE\0"),
            // Adobe: tells decoders which colour transform was used.
            0xee => body.starts_with(b"Adobe"),
            0xe3..=0xef | 0xfe => false,
            _ => true,
        };
        if keep {
            out.extend_from_slice(segment);
            if marker == 0xe0 {
                exif_at = out.len();
            }
        }
        i += 2 + len;
        if marker == 0xda {
            scans += 1;
            let start = i;
            while i < b.len() {
                if b[i] == 0xff
                    && let Some(next) = b.get(i + 1)
                    && !matches!(next, 0x00 | 0xd0..=0xd7 | 0xff)
                {
                    break;
                }
                i += 1;
            }
            out.extend_from_slice(&b[start..i]);
        }
    }
    if (2..=8).contains(&orientation) {
        let mut exif =
            b"\xff\xe1\x00\x22Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01".to_vec();
        exif.extend([0, orientation as u8, 0, 0, 0, 0, 0, 0]);
        out.splice(exif_at..exif_at, exif);
    }
    Some(out)
}

fn tiff_orientation(t: &[u8]) -> Option<u16> {
    let little = match t.get(..4)? {
        b"II\x2a\0" => true,
        b"MM\0\x2a" => false,
        _ => return None,
    };
    let u16_at = |at: usize| -> Option<u16> {
        let raw = t.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(raw)
        } else {
            u16::from_be_bytes(raw)
        })
    };
    let ifd = if little { le32(t, 4)? } else { be32(t, 4)? };
    let count = usize::from(u16_at(ifd)?);
    (0..count)
        .map(|n| ifd + 2 + n * 12)
        .find(|at| u16_at(*at) == Some(0x0112))
        .and_then(|at| u16_at(at + 8))
}

/// Keeps the chunks a decoder needs to draw the picture, and no others.
pub fn strip_png(b: &[u8]) -> Option<Vec<u8>> {
    const KEEP: [&[u8; 4]; 14] = [
        b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"iCCP", b"cICP", b"mDCV", b"cLLI", b"sBIT", b"bKGD",
        b"pHYs", b"acTL", b"fcTL", b"fdAT",
    ];
    let mut out = b.get(..8)?.to_vec();
    let mut i = 8;
    loop {
        let len = be32(b, i)?;
        let end = i.checked_add(len)?.checked_add(12)?;
        let chunk = b.get(i..end)?;
        let name: &[u8; 4] = chunk[4..8].try_into().ok()?;
        // An uppercase first letter marks a chunk that is part of the picture.
        if name[0].is_ascii_uppercase() || KEEP.contains(&name) {
            out.extend_from_slice(chunk);
        }
        if name == b"IEND" {
            return Some(out);
        }
        i = end;
    }
}

pub fn strip_webp(b: &[u8]) -> Option<Vec<u8>> {
    let end = le32(b, 4)?.checked_add(8)?.min(b.len());
    let mut out = b.get(..12)?.to_vec();
    let mut i = 12;
    while i + 8 <= end {
        let len = le32(b, i + 4)?;
        let next = i.checked_add(8)?.checked_add(len)?.checked_add(len & 1)?;
        let chunk = b.get(i..next.min(b.len()))?;
        if chunk.len() < 8 + len {
            return None;
        }
        if !matches!(&chunk[..4], b"EXIF" | b"XMP ") {
            let at = out.len();
            out.extend_from_slice(chunk);
            if &chunk[..4] == b"VP8X" {
                // The header announces EXIF (0x08) and XMP (0x04).
                *out.get_mut(at + 8)? &= !0x0c;
            }
        }
        i = next;
    }
    let size = u32::try_from(out.len() - 8).ok()?;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Some(out)
}

/// Walks MP4/MOV boxes. Boxes with personal data are blanked and turned into
/// `free` boxes of the same length, so every offset in the file stays true.
#[derive(Default)]
struct Mp4 {
    strip: bool,
    size: Option<(i64, i64)>,
}

impl Mp4 {
    /// Returns false if the structure could not be followed to its end.
    fn walk(&mut self, f: &mut File, mut at: u64, end: u64, depth: u8) -> io::Result<bool> {
        while at + 8 <= end {
            let mut head = [0u8; 16];
            f.seek(SeekFrom::Start(at))?;
            f.read_exact(&mut head[..8])?;
            let mut header = 8;
            let mut len = u64::from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]));
            if len == 1 {
                if at + 16 > end {
                    return Ok(false);
                }
                f.read_exact(&mut head[8..])?;
                len = u64::from_be_bytes(head[8..16].try_into().unwrap_or_default());
                header = 16;
            } else if len == 0 {
                len = end - at;
            }
            if len < header || len > end - at {
                return Ok(false);
            }
            let name = &head[4..8];
            match name {
                b"moov" | b"trak" if depth < 3 => {
                    if !self.walk(f, at + header, at + len, depth + 1)? {
                        return Ok(false);
                    }
                }
                b"udta" | b"meta" | b"uuid" if self.strip => {
                    f.seek(SeekFrom::Start(at + 4))?;
                    f.write_all(b"free")?;
                    f.seek(SeekFrom::Start(at + header))?;
                    io::copy(&mut io::repeat(0).take(len - header), f)?;
                }
                b"tkhd" if self.size.is_none() => {
                    let mut body = vec![0u8; (len - header).min(256) as usize];
                    f.read_exact(&mut body)?;
                    self.size = tkhd_size(&body);
                }
                _ => {}
            }
            at += len;
        }
        Ok(true)
    }
}

fn tkhd_size(body: &[u8]) -> Option<(i64, i64)> {
    // The matrix starts after the version-dependent times.
    let matrix = if *body.first()? == 1 { 52 } else { 40 };
    let width = be32(body, matrix + 36)? >> 16;
    let height = be32(body, matrix + 40)? >> 16;
    if width == 0 || height == 0 {
        return None;
    }
    // a == 0 and b != 0: a quarter turn.
    let turned = be32(body, matrix)? == 0 && be32(body, matrix + 4)? != 0;
    let (w, h) = if turned {
        (height, width)
    } else {
        (width, height)
    };
    Some((w as i64, h as i64))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
        let mut s = vec![0xff, marker];
        s.extend(((body.len() + 2) as u16).to_be_bytes());
        s.extend(body);
        s
    }

    fn jpeg(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::RgbImage::from_fn(width, height, |x, y| image::Rgb([x as u8, y as u8, 90]))
            .write_with_encoder(image::codecs::jpeg::JpegEncoder::new(&mut out))
            .unwrap();
        out
    }

    fn exif(orientation: u8) -> Vec<u8> {
        let mut e = b"Exif\0\0II\x2a\0\x08\0\0\0\x02\0".to_vec();
        e.extend([0x12, 0x01, 3, 0, 1, 0, 0, 0, orientation, 0, 0, 0]);
        e.extend([0x25, 0x88, 4, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        e.extend(b"\0\0\0\0GPS-SECRET");
        e
    }

    fn contains(data: &[u8], needle: &[u8]) -> bool {
        data.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn jpeg_loses_location_and_keeps_rotation() {
        let plain = jpeg(40, 20);
        let mut dirty = plain[..2].to_vec();
        dirty.extend(segment(0xe1, &exif(6)));
        dirty.extend(segment(0xe1, b"http://ns.adobe.com/xap/1.0/\0XMP-SECRET"));
        dirty.extend(segment(0xed, b"IPTC-SECRET"));
        dirty.extend(segment(0xfe, b"COMMENT-SECRET"));
        dirty.extend(&plain[2..]);
        dirty.extend(b"trailing video SECRET");

        let clean = strip_jpeg(&dirty).unwrap();
        assert!(!contains(&clean, b"SECRET"));
        assert!(clean.ends_with(&[0xff, 0xd9]));
        // A quarter turn: the 40x20 picture is shown as 20x40.
        let (w, h, _) = draw_thumb(&clean).unwrap();
        assert_eq!((w, h), (20, 40));
        // Cleaning a clean file changes nothing.
        assert_eq!(strip_jpeg(&clean).unwrap(), clean);
    }

    #[test]
    fn jpeg_pixels_are_untouched() {
        let plain = jpeg(64, 64);
        let clean = strip_jpeg(&plain).unwrap();
        assert_eq!(
            image::load_from_memory(&plain).unwrap(),
            image::load_from_memory(&clean).unwrap()
        );
    }

    #[test]
    fn broken_input_is_refused_without_panicking() {
        let whole = {
            let plain = jpeg(16, 16);
            let mut d = plain[..2].to_vec();
            d.extend(segment(0xe1, &exif(6)));
            d.extend(&plain[2..]);
            d
        };
        for cut in 0..whole.len() {
            let _ = strip_jpeg(&whole[..cut]);
            let _ = strip_png(&whole[..cut]);
            let _ = strip_webp(&whole[..cut]);
            let _ = tiff_orientation(&whole[..cut]);
        }
        assert!(strip_jpeg(b"\xff\xd8garbage").is_none());
        assert!(strip_png(b"\x89PNG\r\n\x1a\n\xff\xff\xff\xffIHDR").is_none());
    }

    #[test]
    fn png_loses_text() {
        let mut png = Vec::new();
        image::RgbaImage::new(8, 8)
            .write_with_encoder(image::codecs::png::PngEncoder::new(&mut png))
            .unwrap();
        let ihdr_end = 8 + 25;
        let mut dirty = png[..ihdr_end].to_vec();
        for name in [b"tEXt", b"eXIf", b"iTXt"] {
            dirty.extend(6u32.to_be_bytes());
            dirty.extend(name);
            dirty.extend(b"SECRET\0\0\0\0");
        }
        dirty.extend(&png[ihdr_end..]);
        assert_eq!(strip_png(&dirty).unwrap(), png);
    }

    #[test]
    fn webp_loses_exif() {
        let mut webp = Vec::new();
        image::RgbaImage::new(8, 8)
            .write_with_encoder(image::codecs::webp::WebPEncoder::new_lossless(&mut webp))
            .unwrap();
        let mut dirty = webp.clone();
        dirty.extend(b"EXIF\x07\0\0\0SECRET!\0");
        let size = (dirty.len() - 8) as u32;
        dirty[4..8].copy_from_slice(&size.to_le_bytes());
        assert_eq!(strip_webp(&dirty).unwrap(), webp);
    }

    fn boxed(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut b = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        b.extend(name);
        b.extend(body);
        b
    }

    #[test]
    fn mp4_loses_location_and_keeps_offsets() {
        let mut tkhd = vec![0u8; 84];
        tkhd[40 + 4..40 + 8].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        tkhd[76..80].copy_from_slice(&(1920u32 << 16).to_be_bytes());
        tkhd[80..84].copy_from_slice(&(1080u32 << 16).to_be_bytes());
        let trak = boxed(
            b"trak",
            &[boxed(b"tkhd", &tkhd), boxed(b"udta", b"SECRET")].concat(),
        );
        let moov = boxed(
            b"moov",
            &[
                trak,
                boxed(b"udta", b"\xa9xyz SECRET"),
                boxed(b"meta", b"SECRET"),
            ]
            .concat(),
        );
        let video = [
            boxed(b"ftyp", b"isom\0\0\0\0"),
            moov,
            boxed(b"mdat", b"udta frames"),
        ]
        .concat();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v");
        std::fs::write(&path, &video).unwrap();
        let ty = sniff(&video, "mp4");
        assert_eq!(ty.mime, "video/mp4");
        let done = process(&path, &dir.path().join("t"), ty, true).unwrap();
        assert_eq!((done.width, done.height), (Some(1080), Some(1920)));
        assert!(!done.metadata_left);

        let clean = std::fs::read(&path).unwrap();
        assert_eq!(clean.len(), video.len());
        assert!(!contains(&clean, b"SECRET"));
        assert!(clean.ends_with(b"mdatudta frames"));
    }

    #[test]
    fn types_come_from_content() {
        assert_eq!(sniff(b"<html><script>", "png").kind, "text");
        assert_eq!(
            sniff(b"<svg xmlns=", "svg").mime,
            "text/plain; charset=utf-8"
        );
        assert_eq!(
            sniff("日本".as_bytes().split_last().unwrap().1, "txt").kind,
            "text"
        );
        assert_eq!(
            sniff(b"MZ\x90\0\x03", "exe").mime,
            "application/octet-stream"
        );
        assert_eq!(url_ext("a.tar.GZ"), "gz");
        assert_eq!(url_ext("a.b/../c"), "bin");
        assert_eq!(url_ext(".env"), "bin");
    }
}
