//! Our own code, under the name of the JPEG decoder `zune-jpeg`.
//!
//! GPUI can show pictures and brings that decoder four times, 740 KB of program.
//! The app has no pictures but its icons, which are SVG, and Cargo cannot leave
//! the decoder out. So this has the functions that `image`, `resvg` and `tiff`
//! call, and says of every JPEG that it is not supported. They ask for the header
//! first and stop at that error.
//!
//! If the app ever shows JPEG pictures, remove the line for it under
//! `[patch.crates-io]` in Cargo.toml. If an upgrade needs a function that is not
//! here, the build fails.

use errors::{DecodeErrors, UnsupportedSchemes};
use std::marker::PhantomData;
pub use zune_core;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;

pub mod errors {
    use std::fmt;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum UnsupportedSchemes {
        /// No JPEG at all.
        Everything,
    }

    #[derive(Debug)]
    pub enum DecodeErrors {
        Unsupported(UnsupportedSchemes),
        LargeDimensions(usize),
        Format(String),
    }

    impl fmt::Display for DecodeErrors {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("JPEG pictures are not supported")
        }
    }

    impl std::error::Error for DecodeErrors {}
}

/// Size of a picture. There never is one.
pub struct ImageInfo {
    pub width: u16,
    pub height: u16,
}

pub struct JpegDecoder<T> {
    options: DecoderOptions,
    from: PhantomData<T>,
}

const NONE: DecodeErrors = DecodeErrors::Unsupported(UnsupportedSchemes::Everything);

impl<T> JpegDecoder<T> {
    pub fn new(from: T) -> Self {
        Self::new_with_options(from, DecoderOptions::default())
    }
    pub fn new_with_options(_: T, options: DecoderOptions) -> Self {
        Self { options, from: PhantomData }
    }
    pub fn options(&self) -> &DecoderOptions {
        &self.options
    }
    pub fn set_options(&mut self, options: DecoderOptions) {
        self.options = options;
    }

    pub fn decode_headers(&mut self) -> Result<(), DecodeErrors> {
        Err(NONE)
    }
    pub fn decode(&mut self) -> Result<Vec<u8>, DecodeErrors> {
        Err(NONE)
    }
    pub fn decode_into(&mut self, _: &mut [u8]) -> Result<(), DecodeErrors> {
        Err(NONE)
    }

    pub fn dimensions(&self) -> Option<(usize, usize)> {
        None
    }
    pub fn info(&self) -> Option<ImageInfo> {
        None
    }
    pub fn input_colorspace(&self) -> Option<ColorSpace> {
        None
    }
    pub fn output_colorspace(&self) -> Option<ColorSpace> {
        None
    }
    pub fn icc_profile(&self) -> Option<Vec<u8>> {
        None
    }
    pub fn exif(&self) -> Option<&Vec<u8>> {
        None
    }
    pub fn xmp(&self) -> Option<&Vec<u8>> {
        None
    }
    pub fn iptc(&self) -> Option<&Vec<u8>> {
        None
    }
}
