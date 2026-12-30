use super::{Error, Limits, Webp};
use std::ffi::{c_int, c_void};
use std::sync::OnceLock;

static INIT: OnceLock<Result<(), Error>> = OnceLock::new();

struct Sink {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

// Private ABI shared with vips.h. No libvips objects cross this boundary.
#[repr(C)]
struct MediaOutput {
    context: *mut c_void,
    write: unsafe extern "C" fn(*mut c_void, *const u8, usize) -> bool,
    width: u32,
    height: u32,
}

unsafe extern "C" {
    fn media_init() -> c_int;
    fn media_jpeg_to_webp(
        input: *const u8,
        length: usize,
        max_width: u32,
        max_height: u32,
        max_input_dimension: u32,
        max_input_pixels: u64,
        max_output_dimension: u32,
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

pub(super) fn jpeg_to_webp(
    input: &[u8],
    max_width: u32,
    max_height: u32,
    limits: Limits,
) -> Result<Webp, Error> {
    init()?;

    let mut sink = Sink {
        bytes: Vec::new(),
        limit: limits.max_output_bytes,
        exceeded: false,
    };
    let mut output = MediaOutput {
        context: (&raw mut sink).cast(),
        write,
        width: 0,
        height: 0,
    };

    // SAFETY: input, output and sink stay live until all native work finishes.
    // The wrapper drops the lazy image graph and disconnects the writer on return.
    let status = unsafe {
        media_jpeg_to_webp(
            input.as_ptr(),
            input.len(),
            max_width,
            max_height,
            limits.max_input_dimension,
            limits.max_input_pixels,
            limits.max_output_dimension,
            &mut output,
        )
    };

    match status {
        _ if sink.exceeded => Err(Error::LimitExceeded),
        0 => Ok(Webp {
            bytes: sink.bytes,
            width: output.width,
            height: output.height,
        }),
        1 => Err(Error::InvalidImage),
        2 => Err(Error::LimitExceeded),
        _ => Err(Error::Processing),
    }
}

unsafe extern "C" fn write(context: *mut c_void, data: *const u8, len: usize) -> bool {
    // SAFETY: the synchronous saver serializes callbacks and borrows the sink
    // exclusively. The encoder owns the source bytes until this callback returns.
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
