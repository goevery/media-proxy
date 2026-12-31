//! Synchronous image processing. Only compressed bytes cross the native boundary.

use crate::transformation::{ImageTransformation, InputFormat};
use std::ffi::{c_int, c_void};
use std::sync::OnceLock;

static INIT: OnceLock<Result<(), Error>> = OnceLock::new();

#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub(crate) max_input_dimension: u32,
    pub(crate) max_input_pixels: u64,
    pub(crate) max_output_dimension: u32,
    pub(crate) max_output_bytes: usize,
}

#[derive(Debug)]
pub(crate) struct EncodedImage {
    pub(crate) input_format: InputFormat,
    pub(crate) bytes: Vec<u8>,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Error {
    Initialization,
    UnsupportedFormat,
    InvalidImage,
    LimitExceeded,
    OutputTooLarge,
    Processing,
}

struct Sink {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

// Private ABI shared with vips.h. Zero means an omitted bound.
#[repr(C)]
struct MediaOptions {
    format: c_int,
    width: u32,
    height: u32,
    max_input_dimension: u32,
    max_input_pixels: u64,
    max_output_dimension: u32,
}

#[repr(C)]
struct MediaOutput {
    context: *mut c_void,
    write: unsafe extern "C" fn(*mut c_void, *const u8, usize) -> bool,
    input_format: c_int,
    width: u32,
    height: u32,
}

unsafe extern "C" {
    fn media_init() -> c_int;
    fn media_transform(
        data: *const u8,
        length: usize,
        options: *const MediaOptions,
        output: *mut MediaOutput,
    ) -> c_int;
}

/// Initialize once before starting worker threads. libvips lives until process exit.
pub(crate) fn init() -> Result<(), Error> {
    *INIT.get_or_init(|| {
        // SAFETY: OnceLock serializes initialization with every caller below.
        match unsafe { media_init() } {
            0 => Ok(()),
            _ => Err(Error::Initialization),
        }
    })
}

/// Fit the first frame or page, enlarging only vectors, and encode a static image.
pub(crate) fn transform(
    input: &[u8],
    request: ImageTransformation,
    limits: Limits,
) -> Result<EncodedImage, Error> {
    if request.width == Some(0) || request.height == Some(0) {
        return Err(Error::LimitExceeded);
    }

    init()?;
    let options = MediaOptions {
        format: request.format as c_int,
        width: request.width.unwrap_or(0),
        height: request.height.unwrap_or(0),
        max_input_dimension: limits.max_input_dimension,
        max_input_pixels: limits.max_input_pixels,
        max_output_dimension: limits.max_output_dimension,
    };
    let mut sink = Sink {
        bytes: Vec::new(),
        limit: limits.max_output_bytes,
        exceeded: false,
    };
    let mut output = MediaOutput {
        context: (&raw mut sink).cast(),
        write,
        input_format: 0,
        width: 0,
        height: 0,
    };

    // SAFETY: the input, options and sink outlive the synchronous call. C drops
    // the lazy image graph and disconnects the writer before returning.
    let status = unsafe { media_transform(input.as_ptr(), input.len(), &options, &mut output) };

    match status {
        _ if sink.exceeded => Err(Error::OutputTooLarge),
        0 => Ok(EncodedImage {
            input_format: match output.input_format {
                1 => InputFormat::Jpeg,
                2 => InputFormat::Png,
                3 => InputFormat::Webp,
                4 => InputFormat::Avif,
                5 => InputFormat::Heic,
                6 => InputFormat::Gif,
                7 => InputFormat::Tiff,
                8 => InputFormat::Jxl,
                9 => InputFormat::Svg,
                _ => return Err(Error::Processing),
            },
            bytes: sink.bytes,
            width: output.width,
            height: output.height,
        }),
        1 => Err(Error::InvalidImage),
        2 => Err(Error::LimitExceeded),
        4 => Err(Error::UnsupportedFormat),
        _ => Err(Error::Processing),
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Initialization => "failed to initialize the required libvips codecs",
            Self::UnsupportedFormat => "unsupported or unrecognized image format",
            Self::InvalidImage => "invalid image",
            Self::LimitExceeded => "image exceeds processing limits",
            Self::OutputTooLarge => "encoded image exceeds the byte limit",
            Self::Processing => "image processing failed",
        })
    }
}

impl std::error::Error for Error {}

unsafe extern "C" fn write(context: *mut c_void, data: *const u8, len: usize) -> bool {
    // SAFETY: the synchronous saver serializes calls and borrows the sink
    // exclusively. The encoder owns the chunk until this callback returns.
    let sink = unsafe { &mut *context.cast::<Sink>() };
    if len > sink.limit - sink.bytes.len() {
        sink.exceeded = true;

        return false;
    }

    if len != 0 {
        let chunk = unsafe { std::slice::from_raw_parts(data, len) };
        sink.bytes.extend_from_slice(chunk);
    }

    true
}

#[cfg(test)]
mod tests;
