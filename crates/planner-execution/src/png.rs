//! Actual bounded PNG decoding, not just header/CRC inspection.
use crate::{Result, invalid};
use image::{DynamicImage, GenericImageView, ImageFormat};
use std::io::Cursor;
pub const MAX_BYTES: usize = 2 * 1024 * 1024;
pub fn decode(bytes: &[u8]) -> Result<DynamicImage> {
    planner_planning::daily::validate_png(bytes)?;
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(32 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode()?;
    if u64::from(image.width()) * u64::from(image.height()) > 4194304 {
        return Err(invalid("PNG decoded pixel budget"));
    }
    Ok(image)
}
pub fn encode(image: &DynamicImage) -> Result<Vec<u8>> {
    let (w, h) = image.dimensions();
    if w == 0 || h == 0 || w > 4096 || h > 4096 || u64::from(w) * u64::from(h) > 4194304 {
        return Err(invalid("PNG output dimensions"));
    }
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, ImageFormat::Png)?;
    let bytes = out.into_inner();
    if bytes.len() > MAX_BYTES {
        return Err(invalid("PNG output byte budget"));
    }
    decode(&bytes)?;
    Ok(bytes)
}
pub fn crop(bytes: &[u8], roi: [u32; 4]) -> Result<Vec<u8>> {
    let image = decode(bytes)?;
    let [x, y, w, h] = roi;
    if w == 0
        || h == 0
        || x.checked_add(w).is_none_or(|right| right > image.width())
        || y.checked_add(h)
            .is_none_or(|bottom| bottom > image.height())
    {
        return Err(invalid("crop ROI outside screenshot"));
    }
    encode(&image.crop_imm(x, y, w, h))
}
