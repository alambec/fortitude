//! Size of encapsulated frames, checked before they are decoded.
//!
//! The decoders allocate the image announced by the header of the compressed stream, or by the
//! attributes of the instance, before reading its pixels: a file of a few hundred bytes can ask
//! for terabytes, and a failed allocation stops the process. Headers are read as the decoders
//! read them, so that both see the same size.

use std::io::{Cursor, Read};

use charls::CharLS;
use dicom_core::Tag;
use dicom_dictionary_std::tags;
use dicom_object::DefaultDicomObject;
use flate2::read::DeflateDecoder;
use jpeg_decoder::PixelFormat;
use memchr::memmem;

use crate::jpeg::MAX_SAMPLES;

/// Start of a JPEG stream (SOI).
const JPEG_START: &[u8] = &[0xFF, 0xD8];
/// Start of a JPEG 2000 codestream (SOC, then SIZ).
const J2K_START: &[u8] = &[0xFF, 0x4F, 0xFF, 0x51];
/// Start of a JP2 file, which holds a codestream.
const JP2_START: &[u8] = &[0, 0, 0, 12, b'j', b'P', b' ', b' '];

/// Most samples of a JPEG stream per byte: a block of 64 samples takes at least one bit, and
/// subsampled (4:2:0) color images have half the samples of their decoded frames.
const MAX_JPEG_RATIO: u64 = 1024;

enum Codec {
    Jpeg,
    JpegLs,
    Jpeg2000,
    /// Deflated Image Frame Compression: one fragment per frame, inflated whatever its size.
    Deflate,
    /// Sized by the attributes only.
    Other,
}

impl Codec {
    fn of(transfer_syntax: &str) -> Self {
        let uid = transfer_syntax.trim_end_matches(['\0', ' ']);
        if uid == "1.2.840.10008.1.2.8.1" {
            return Codec::Deflate;
        }
        match uid.strip_prefix("1.2.840.10008.1.2.4.") {
            Some("80" | "81") => Codec::JpegLs,
            Some("90" | "91" | "92" | "93" | "201" | "202" | "203") => Codec::Jpeg2000,
            Some(_) => Codec::Jpeg,
            None => Codec::Other,
        }
    }
}

/// Check the encapsulated frames of `obj` before one of them is decoded: they must not be larger
/// than its attributes say, nor than [`MAX_SAMPLES`]. Native pixel data is always accepted.
pub fn check(obj: &DefaultDicomObject) -> Result<(), String> {
    streams(obj).map(|_| ())
}

/// [`check`], before all frames of `obj` are decoded to one value.
pub fn check_all(obj: &DefaultDicomObject) -> Result<(), String> {
    let Some(streams) = streams(obj)? else {
        return Ok(());
    };
    let frames = attribute(obj, tags::NUMBER_OF_FRAMES).unwrap_or(1).max(1);
    if frames > streams.count {
        return Err(format!(
            "{frames} frames announced, {} can be decoded",
            streams.count
        ));
    }
    let samples = streams.samples_per_frame.saturating_mul(frames);
    let bytes = samples.saturating_mul(
        attribute(obj, tags::BITS_ALLOCATED)
            .unwrap_or(8)
            .div_ceil(8),
    );
    // The length of a value is a 32-bit integer.
    if bytes >= u64::from(u32::MAX) || samples > streams.max_samples {
        return Err(format!("{frames} frames of {bytes} bytes are too large"));
    }
    Ok(())
}

/// The compressed streams of an object.
struct Streams {
    /// By the attributes.
    samples_per_frame: u64,
    /// At least the number of frames which can be decoded.
    count: u64,
    /// At least the number of samples which can be decoded from all streams.
    max_samples: u64,
}

/// The streams of `obj`, whose sizes were checked; None for native pixel data.
fn streams(obj: &DefaultDicomObject) -> Result<Option<Streams>, String> {
    let Some(fragments) = obj
        .element_opt(tags::PIXEL_DATA)
        .ok()
        .flatten()
        .and_then(|e| e.value().fragments())
    else {
        return Ok(None);
    };
    let dimension = |tag| attribute(obj, tag).unwrap_or(0);
    let expected = dimension(tags::COLUMNS)
        .saturating_mul(dimension(tags::ROWS))
        .saturating_mul(attribute(obj, tags::SAMPLES_PER_PIXEL).unwrap_or(1));
    if expected > MAX_SAMPLES as u64 {
        return Err(format!("frames of {expected} samples are too large"));
    }
    let fit = |samples: u64| {
        if samples > expected {
            return Err(format!(
                "compressed frame of {samples} samples, {expected} expected"
            ));
        }
        Ok(())
    };
    let mut streams = Streams {
        samples_per_frame: expected,
        count: fragments.len() as u64,
        max_samples: u64::MAX,
    };
    let codec = Codec::of(obj.meta().transfer_syntax());
    match codec {
        Codec::Other => return Ok(Some(streams)),
        Codec::Deflate => {
            let bits = expected * attribute(obj, tags::BITS_ALLOCATED).unwrap_or(8);
            let bytes = bits.div_ceil(8).next_multiple_of(2);
            if fragments.iter().any(|f| inflates_beyond(f, bytes)) {
                return Err(format!("deflated frame of more than {bytes} bytes"));
            }
            return Ok(Some(streams));
        }
        Codec::Jpeg | Codec::JpegLs | Codec::Jpeg2000 => {}
    }
    // A frame may span several fragments, its header too.
    let data = fragments.concat();
    // Frames start with a fragment, except JPEG ones: all frames are decoded from the joined
    // fragments, wherever they start.
    let starts = fragments.iter().scan(0, |next, fragment| {
        let start = *next;
        *next += fragment.len();
        Some(start)
    });
    match codec {
        Codec::Jpeg => {
            streams.count = 0;
            for start in memmem::find_iter(&data, JPEG_START) {
                if let Some(samples) = jpeg_samples(&data[start..]) {
                    fit(samples)?;
                    streams.count += 1;
                }
            }
            streams.max_samples = (data.len() as u64).saturating_mul(MAX_JPEG_RATIO);
        }
        Codec::JpegLs => {
            for start in starts.filter(|&start| data[start..].starts_with(JPEG_START)) {
                if let Some(samples) = jpeg_ls_samples(&data[start..]) {
                    fit(samples)?;
                }
            }
        }
        Codec::Jpeg2000 => {
            let mut jp2 = false;
            for start in starts {
                let stream = &data[start..];
                jp2 |= stream.starts_with(JP2_START);
                if let Some(samples) = jpeg_2000_samples(stream) {
                    fit(samples)?;
                }
            }
            if jp2 {
                // The codestream is in a box of the file, and a palette makes it larger.
                for start in memmem::find_iter(&data, J2K_START) {
                    if let Some(samples) = jpeg_2000_samples(&data[start..]) {
                        fit(samples)?;
                    }
                }
                if memmem::find(&data, b"pclr").is_some() {
                    return Err("JP2 files with a palette are not supported".into());
                }
            }
        }
        Codec::Deflate | Codec::Other => {}
    }
    Ok(Some(streams))
}

/// Whether `fragment` inflates to more than `bytes`; errors are left to the decoder.
fn inflates_beyond(fragment: &[u8], bytes: u64) -> bool {
    let mut inflated = DeflateDecoder::new(fragment).take(bytes + 1);
    let mut buffer = [0; 1 << 14];
    let mut total = 0;
    while let Ok(n @ 1..) = inflated.read(&mut buffer) {
        total += n as u64;
    }
    total > bytes
}

/// Samples of a JPEG stream, None when the decoder refuses its header.
fn jpeg_samples(stream: &[u8]) -> Option<u64> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(stream));
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    let components = match info.pixel_format {
        PixelFormat::L8 | PixelFormat::L16 => 1,
        PixelFormat::RGB24 => 3,
        PixelFormat::CMYK32 => 4,
    };
    Some(u64::from(info.width) * u64::from(info.height) * components)
}

/// Samples of a JPEG-LS stream, None when the decoder refuses its header.
fn jpeg_ls_samples(stream: &[u8]) -> Option<u64> {
    let info = CharLS::default().get_frame_info(stream).ok()?;
    let components = u64::try_from(info.component_count).ok()?;
    Some(
        u64::from(info.width)
            .saturating_mul(info.height.into())
            .saturating_mul(components),
    )
}

/// Samples of a JPEG 2000 codestream, from its SIZ segment, which always comes first.
fn jpeg_2000_samples(stream: &[u8]) -> Option<u64> {
    if !stream.starts_with(J2K_START) {
        return None;
    }
    let word = |at: usize| Some(u32::from_be_bytes(stream.get(at..at + 4)?.try_into().ok()?));
    // Xsiz, Ysiz, XOsiz and YOsiz: the image goes from its offset to its size.
    let width = word(8)?.saturating_sub(word(16)?);
    let height = word(12)?.saturating_sub(word(20)?);
    let components = u16::from_be_bytes(stream.get(40..42)?.try_into().ok()?);
    Some(
        u64::from(width)
            .saturating_mul(height.into())
            .saturating_mul(components.into()),
    )
}

fn attribute(obj: &DefaultDicomObject, tag: Tag) -> Option<u64> {
    obj.element_opt(tag).ok().flatten()?.to_int::<u64>().ok()
}
