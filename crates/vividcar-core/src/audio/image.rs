//! Embedded cover image sniffing, extent finding and dimension probing.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Unknown,
    Jpeg,
    Png,
    Gif,
    Bmp,
    WebP,
}

impl ImageFormat {
    pub fn mime_type(self) -> &'static str {
        match self {
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Png => "image/png",
            ImageFormat::Gif => "image/gif",
            ImageFormat::Bmp => "image/bmp",
            ImageFormat::WebP => "image/webp",
            ImageFormat::Unknown => "application/octet-stream",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            ImageFormat::Jpeg => ".jpg",
            ImageFormat::Png => ".png",
            ImageFormat::Gif => ".gif",
            ImageFormat::Bmp => ".bmp",
            ImageFormat::WebP => ".webp",
            ImageFormat::Unknown => ".bin",
        }
    }
}

/// Identifies an embedded image from its leading bytes.
pub fn detect_image(head: &[u8]) -> ImageFormat {
    if head.len() >= 3 && head[0] == 0xFF && head[1] == 0xD8 && head[2] == 0xFF {
        return ImageFormat::Jpeg;
    }
    if head.len() >= 8 && head[0..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
        return ImageFormat::Png;
    }
    if head.len() >= 6 && &head[0..4] == b"GIF8" {
        return ImageFormat::Gif;
    }
    if head.len() >= 2 && head[0] == 0x42 && head[1] == 0x4D {
        return ImageFormat::Bmp;
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return ImageFormat::WebP;
    }
    ImageFormat::Unknown
}

/// Finds where an image actually ends, so trailing container padding is never tagged onto it.
/// Falls back to the whole buffer when no end marker is found.
pub fn find_image_length(data: &[u8], format: ImageFormat) -> usize {
    match format {
        ImageFormat::Jpeg => {
            // JPEG ends with EOI (FF D9). The last marker in the block wins, since entropy-coded
            // data cannot contain FF D9 without stuffing.
            let mut i = data.len().saturating_sub(2) as isize;
            while i >= 2 {
                let iu = i as usize;
                if data[iu] == 0xFF && data[iu + 1] == 0xD9 {
                    return iu + 2;
                }
                i -= 1;
            }
            data.len()
        }
        ImageFormat::Png => {
            // PNG ends with the IEND chunk: length(0) + "IEND" + CRC.
            const IEND: [u8; 12] = [0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82];
            if data.len() >= IEND.len() {
                for i in (0..=data.len() - IEND.len()).rev() {
                    if data[i..i + IEND.len()] == IEND {
                        return i + IEND.len();
                    }
                }
            }
            data.len()
        }
        _ => data.len(),
    }
}

/// Pixel dimensions and bit depth of a cover image, read from its own header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageInfo {
    pub width: i32,
    pub height: i32,
    pub bit_depth: i32,
    pub color_components: i32,
}

impl ImageInfo {
    /// Bits per pixel as FLAC's PICTURE block expects it (depth x components).
    pub fn depth_bits(&self) -> i32 {
        self.bit_depth * self.color_components.max(1)
    }
}

pub fn probe_image(data: &[u8], format: ImageFormat) -> Option<ImageInfo> {
    match format {
        ImageFormat::Jpeg => read_jpeg(data),
        ImageFormat::Png => read_png(data),
        _ => None,
    }
}

fn read_png(data: &[u8]) -> Option<ImageInfo> {
    // 8-byte signature, then IHDR: length(4) "IHDR" width(4) height(4) depth(1) colorType(1)
    const IHDR_OFFSET: usize = 8;
    if data.len() < IHDR_OFFSET + 25 {
        return None;
    }
    if &data[IHDR_OFFSET + 4..IHDR_OFFSET + 8] != b"IHDR" {
        return None;
    }
    let width = i32::from_be_bytes(data[IHDR_OFFSET + 8..IHDR_OFFSET + 12].try_into().ok()?);
    let height = i32::from_be_bytes(data[IHDR_OFFSET + 12..IHDR_OFFSET + 16].try_into().ok()?);
    let bit_depth = data[IHDR_OFFSET + 16] as i32;
    let color_type = data[IHDR_OFFSET + 17];
    let components = match color_type {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => 3,
    };
    Some(ImageInfo {
        width,
        height,
        bit_depth,
        color_components: components,
    })
}

fn read_jpeg(data: &[u8]) -> Option<ImageInfo> {
    let mut position = 2usize; // skip SOI
    while position + 4 <= data.len() {
        if data[position] != 0xFF {
            position += 1;
            continue;
        }
        let marker = data[position + 1];
        position += 2;

        // Standalone markers carry no length.
        if marker == 0xD8 || marker == 0xD9 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if position + 2 > data.len() {
            return None;
        }
        let segment_length = u16::from_be_bytes([data[position], data[position + 1]]) as usize;
        if segment_length < 2 || position + segment_length > data.len() {
            return None;
        }

        // SOF0..SOF15, excluding the non-frame markers DHT (C4), JPG (C8) and DAC (CC).
        let is_sof = (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC;
        if is_sof {
            if segment_length < 8 {
                return None;
            }
            let precision = data[position + 2] as i32;
            let height = u16::from_be_bytes([data[position + 3], data[position + 4]]) as i32;
            let width = u16::from_be_bytes([data[position + 5], data[position + 6]]) as i32;
            let components = data[position + 7] as i32;
            return Some(ImageInfo {
                width,
                height,
                bit_depth: precision,
                color_components: components,
            });
        }

        position += segment_length;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_formats() {
        assert_eq!(detect_image(&[0xFF, 0xD8, 0xFF, 0xE0]), ImageFormat::Jpeg);
        assert_eq!(detect_image(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0]), ImageFormat::Png);
        assert_eq!(detect_image(b"GIF89a"), ImageFormat::Gif);
        assert_eq!(detect_image(b"BM1234"), ImageFormat::Bmp);
        assert_eq!(detect_image(b"RIFFxxxxWEBP"), ImageFormat::WebP);
        assert_eq!(detect_image(b"nope"), ImageFormat::Unknown);
    }

    #[test]
    fn finds_jpeg_end_marker() {
        let mut data = vec![0xFF, 0xD8, 0x00, 0x00, 0xFF, 0xD9];
        data.extend_from_slice(&[0u8; 32]);
        assert_eq!(find_image_length(&data, ImageFormat::Jpeg), 6);
    }

    #[test]
    fn probes_png_dimensions() {
        let mut png = vec![0u8; 33];
        png[0..8].copy_from_slice(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        png[12..16].copy_from_slice(b"IHDR");
        png[16..20].copy_from_slice(&640i32.to_be_bytes());
        png[20..24].copy_from_slice(&480i32.to_be_bytes());
        png[24] = 8;
        png[25] = 2;
        let info = probe_image(&png, ImageFormat::Png).unwrap();
        assert_eq!(info, ImageInfo { width: 640, height: 480, bit_depth: 8, color_components: 3 });
        assert_eq!(info.depth_bits(), 24);
    }
}
