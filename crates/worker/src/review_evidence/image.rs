use std::{
    collections::BTreeSet,
    fs::File,
    io::{BufWriter, Cursor, Seek, Write},
};

use autofactum_workflow_schema::ArtifactError::{
    self, BinaryRejected, ScannerUnavailable, SizeExceeded,
};

const MAX_BYTES: usize = 5 * 1024 * 1024;
const MAX_SIDE: u32 = 4096;
const MAX_PIXELS: u64 = 8 * 1024 * 1024;
const MAX_DECODER_BYTES: usize = 64 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 64 * 1024;
const MAX_CHUNKS: usize = 4096;

pub(super) struct Raster {
    width: u32,
    height: u32,
    channels: usize,
    pixels: Vec<u8>,
}

impl Raster {
    pub(super) fn has_transparency(&self) -> bool {
        matches!(self.channels, 2 | 4)
            && self
                .pixels
                .chunks_exact(self.channels)
                .any(|p| p[self.channels - 1] != 255)
    }

    pub(super) fn to_ppm(&self, background: u8) -> Result<File, ArtifactError> {
        let mut file = tempfile::tempfile().map_err(|_| ScannerUnavailable)?;
        {
            let mut out = BufWriter::new(&mut file);
            write!(out, "P6\n{} {}\n255\n", self.width, self.height)
                .map_err(|_| ScannerUnavailable)?;
            for pixel in self.pixels.chunks_exact(self.channels) {
                let (rgb, alpha) = match *pixel {
                    [l] => ([l; 3], 255),
                    [l, a] => ([l; 3], a),
                    [r, g, b] => ([r, g, b], 255),
                    [r, g, b, a] => ([r, g, b], a),
                    _ => return Err(BinaryRejected),
                };
                let alpha = u16::from(alpha);
                let rgb = rgb.map(|c| {
                    ((u16::from(c) * alpha + u16::from(background) * (255 - alpha) + 127) / 255)
                        as u8
                });
                out.write_all(&rgb).map_err(|_| ScannerUnavailable)?;
            }
            out.flush().map_err(|_| ScannerUnavailable)?;
        }
        file.rewind().map_err(|_| ScannerUnavailable)?;
        Ok(file)
    }
}

pub(super) fn decode(
    media_type: &str,
    bytes: &[u8],
    scan_metadata: impl Fn(&[u8]) -> Result<(), ArtifactError>,
) -> Result<Raster, ArtifactError> {
    if bytes.len() > MAX_BYTES {
        return Err(SizeExceeded);
    }
    match media_type {
        "image/png" => decode_png(bytes, scan_metadata),
        "image/webp" => decode_webp(bytes),
        _ => Err(BinaryRejected),
    }
}

fn check_dimensions(width: u32, height: u32) -> Result<(), ArtifactError> {
    if width == 0 || height == 0 {
        return Err(BinaryRejected);
    }
    if width > MAX_SIDE || height > MAX_SIDE || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(SizeExceeded);
    }
    Ok(())
}

fn decode_png(
    bytes: &[u8],
    scan_metadata: impl Fn(&[u8]) -> Result<(), ArtifactError>,
) -> Result<Raster, ArtifactError> {
    let mut chunks = bytes
        .strip_prefix(b"\x89PNG\r\n\x1a\n")
        .ok_or(BinaryRejected)?;
    let mut text_bytes = 0;
    let mut singleton_chunks = BTreeSet::new();
    let mut idat = false;
    let mut idat_closed = false;
    let mut complete = false;
    for index in 0..MAX_CHUNKS {
        let header = chunks.get(..8).ok_or(BinaryRejected)?;
        let len = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        // Work within already bounded input; do not allocate using chunk sizes.
        if len > chunks.len() - 8 {
            return Err(BinaryRejected);
        }
        let (chunk, rest) = chunks.split_at(8 + len);
        let crc = rest.get(..4).ok_or(BinaryRejected)?;
        if crc32fast::hash(&chunk[4..]).to_be_bytes() != crc {
            return Err(BinaryRejected);
        }
        chunks = &rest[4..];
        let kind = &chunk[4..8];
        let data = &chunk[8..];
        if index == 0 && kind != b"IHDR" {
            return Err(BinaryRejected);
        }
        if idat && kind != b"IDAT" {
            idat_closed = true;
        }
        match kind {
            b"IHDR" if index == 0 && len == 13 => {
                check_dimensions(
                    u32::from_be_bytes(data[..4].try_into().unwrap()),
                    u32::from_be_bytes(data[4..8].try_into().unwrap()),
                )?;
            }
            b"IDAT" if !idat_closed => idat = true,
            b"IEND" if idat && len == 0 && chunks.is_empty() => {
                complete = true;
                break;
            }
            b"PLTE" | b"tRNS" | b"sRGB" | b"gAMA" | b"cHRM" | b"pHYs" | b"sBIT" | b"bKGD"
                if !idat =>
            {
                let length_ok = match kind {
                    b"PLTE" => (3..=768).contains(&len) && len.is_multiple_of(3),
                    b"tRNS" => (1..=256).contains(&len),
                    b"sRGB" => len == 1,
                    b"gAMA" => len == 4,
                    b"cHRM" => len == 32,
                    b"pHYs" => len == 9,
                    b"sBIT" => (1..=4).contains(&len),
                    b"bKGD" => matches!(len, 1 | 2 | 6),
                    _ => false,
                };
                if !length_ok || !singleton_chunks.insert(kind) {
                    return Err(BinaryRejected);
                }
            }
            b"tEXt" => {
                text_bytes += len;
                if text_bytes > MAX_METADATA_BYTES {
                    return Err(SizeExceeded);
                }
                let separator = data.iter().position(|&b| b == 0).ok_or(BinaryRejected)?;
                if !(1..=79).contains(&separator) || data[separator + 1..].contains(&0) {
                    return Err(BinaryRejected);
                }
                // PNG tEXt is Latin-1. Scan literal fields as well as the
                // full file (scanned by ArtifactGuard before this step).
                scan_metadata(&data[..separator])?;
                scan_metadata(&data[separator + 1..])?;
            }
            b"IHDR" | b"IDAT" | b"IEND" | b"acTL" | b"fcTL" | b"fdAT" => {
                return Err(BinaryRejected);
            }
            // Compressed, private, or otherwise unsupported metadata cannot
            // be certified by a raw-byte scan alone.
            _ => return Err(ScannerUnavailable),
        }
    }
    if !complete {
        return Err(SizeExceeded);
    }
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(bytes),
        png::Limits {
            bytes: MAX_DECODER_BYTES,
        },
    );
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|_| BinaryRejected)?;
    let size = reader.output_buffer_size().ok_or(SizeExceeded)?;
    if size > MAX_PIXELS as usize * 4 {
        return Err(SizeExceeded);
    }
    let mut pixels = vec![0; size];
    let frame = reader.next_frame(&mut pixels).map_err(|_| BinaryRejected)?;
    reader.finish().map_err(|_| BinaryRejected)?;
    pixels.truncate(frame.buffer_size());
    Ok(Raster {
        width: frame.width,
        height: frame.height,
        channels: frame.color_type.samples(),
        pixels,
    })
}

fn decode_webp(bytes: &[u8]) -> Result<Raster, ArtifactError> {
    let header = bytes.get(..12).ok_or(BinaryRejected)?;
    if &header[..4] != b"RIFF"
        || &header[8..] != b"WEBP"
        || u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize != bytes.len() - 8
    {
        return Err(BinaryRejected);
    }
    let mut chunks = &bytes[12..];
    let mut extended = None;
    let mut alpha = false;
    let mut image = false;
    let mut lossless = false;
    while !chunks.is_empty() {
        let header = chunks.get(..8).ok_or(BinaryRejected)?;
        let len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        let (data, rest) = chunks[8..].split_at_checked(len).ok_or(BinaryRejected)?;
        chunks = if len.is_multiple_of(2) {
            rest
        } else {
            rest.strip_prefix(&[0]).ok_or(BinaryRejected)?
        };
        match &header[..4] {
            b"VP8X" if extended.is_none() && !image && !alpha && len == 10 => {
                if data[0] & 0x02 != 0 {
                    return Err(BinaryRejected);
                }
                if data[0] & 0x2c != 0 {
                    return Err(ScannerUnavailable);
                }
                if data[0] & !0x10 != 0 || data[1..4] != [0; 3] {
                    return Err(BinaryRejected);
                }
                let side = |s: &[u8]| 1 + u32::from_le_bytes([s[0], s[1], s[2], 0]);
                let width = side(&data[4..7]);
                let height = side(&data[7..10]);
                check_dimensions(width, height)?;
                extended = Some((width, height, data[0] & 0x10 != 0));
            }
            b"ALPH" if extended.is_some_and(|(_, _, a)| a) && !alpha && !image => alpha = true,
            b"VP8 " if !image => image = true,
            b"VP8L" if !image && !alpha => {
                image = true;
                lossless = true;
            }
            b"VP8X" | b"ALPH" | b"VP8 " | b"VP8L" | b"ANIM" | b"ANMF" => {
                return Err(BinaryRejected);
            }
            _ => return Err(ScannerUnavailable),
        }
    }
    if !image || (!lossless && extended.is_some_and(|(_, _, a)| a != alpha)) {
        return Err(BinaryRejected);
    }
    let mut decoder =
        image_webp::WebPDecoder::new(Cursor::new(bytes)).map_err(|_| BinaryRejected)?;
    decoder.set_memory_limit(MAX_DECODER_BYTES);
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height)?;
    if decoder.is_animated()
        || extended.is_some_and(|(w, h, a)| (w, h, a) != (width, height, decoder.has_alpha()))
    {
        return Err(BinaryRejected);
    }
    let channels = if decoder.has_alpha() { 4 } else { 3 };
    let size = decoder.output_buffer_size().ok_or(SizeExceeded)?;
    if size != width as usize * height as usize * channels {
        return Err(BinaryRejected);
    }
    let mut pixels = vec![0; size];
    decoder
        .read_image(&mut pixels)
        .map_err(|_| BinaryRejected)?;
    Ok(Raster {
        width,
        height,
        channels,
        pixels,
    })
}
