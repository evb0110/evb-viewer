use scan_primitives::{BinaryImage, GrayImage};

pub fn encode_p4_bilevel(image: &BinaryImage) -> Result<Vec<u8>, String> {
    evb_raster_io::encode_p4_bilevel(image).map_err(|error| error.to_string())
}

pub fn decode_p4(bytes: &[u8], max_pixels: u64, max_dimension: u32) -> Result<GrayImage, String> {
    evb_raster_io::decode_p4(bytes, max_pixels, max_dimension).map_err(|error| error.to_string())
}
