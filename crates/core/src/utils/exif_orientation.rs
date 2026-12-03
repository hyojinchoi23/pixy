use super::photon::PhotonImage;

fn read_orientation_from_tiff(bytes: &[u8], tiff_start: usize) -> u32 {
    if tiff_start + 8 > bytes.len() {
        return 1;
    }
    let little_endian =
        (u16::from(bytes[tiff_start]) << 8 | u16::from(bytes[tiff_start + 1])) == 0x4949;
    let read16 = |position: usize| -> u32 {
        let first = u32::from(bytes.get(position).copied().unwrap_or(0));
        let second = u32::from(bytes.get(position + 1).copied().unwrap_or(0));
        if little_endian {
            first | (second << 8)
        } else {
            (first << 8) | second
        }
    };
    let read32 = |position: usize| -> u32 {
        let byte = |offset: usize| u32::from(bytes.get(position + offset).copied().unwrap_or(0));
        if little_endian {
            byte(0) | (byte(1) << 8) | (byte(2) << 16) | (byte(3) << 24)
        } else {
            (byte(0) << 24) | (byte(1) << 16) | (byte(2) << 8) | byte(3)
        }
    };
    let ifd_start = tiff_start + read32(tiff_start + 4) as usize;
    if ifd_start + 2 > bytes.len() {
        return 1;
    }
    let entry_count = read16(ifd_start) as usize;
    for index in 0..entry_count {
        let entry_position = ifd_start + 2 + index * 12;
        if entry_position + 12 > bytes.len() {
            return 1;
        }
        if read16(entry_position) == 0x0112 {
            let value = read16(entry_position + 8);
            return if (1..=8).contains(&value) { value } else { 1 };
        }
    }
    1
}

fn has_exif_header(bytes: &[u8], offset: usize) -> bool {
    bytes.get(offset..offset + 6) == Some(b"Exif\0\0")
}

fn find_jpeg_tiff_offset(bytes: &[u8]) -> Option<usize> {
    let mut offset = 2;
    while offset + 1 < bytes.len() {
        if bytes[offset] != 0xff {
            return None;
        }
        let marker = bytes[offset + 1];
        if marker == 0xff {
            offset += 1;
            continue;
        }
        if marker == 0xe1 {
            if offset + 4 >= bytes.len() {
                return None;
            }
            let segment_start = offset + 4;
            if segment_start + 6 > bytes.len() {
                return None;
            }
            if has_exif_header(bytes, segment_start) {
                return Some(segment_start + 6);
            }
        }
        if offset + 4 > bytes.len() {
            return None;
        }
        let length = usize::from(bytes[offset + 2]) << 8 | usize::from(bytes[offset + 3]);
        offset += 2 + length;
    }
    None
}

fn find_webp_tiff_offset(bytes: &[u8]) -> Option<usize> {
    let mut offset = 12;
    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size = usize::try_from(u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]))
        .ok()?;
        let data_start = offset + 8;
        if chunk_id == b"EXIF" {
            if data_start + chunk_size > bytes.len() {
                return None;
            }
            return Some(if chunk_size >= 6 && has_exif_header(bytes, data_start) {
                data_start + 6
            } else {
                data_start
            });
        }
        offset = data_start + chunk_size + (chunk_size % 2);
    }
    None
}

fn get_exif_orientation(bytes: &[u8]) -> u32 {
    let tiff_offset = if bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] == 0xd8 {
        find_jpeg_tiff_offset(bytes)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        find_webp_tiff_offset(bytes)
    } else {
        None
    };
    tiff_offset.map_or(1, |offset| read_orientation_from_tiff(bytes, offset))
}

type DstIndex = fn(x: usize, y: usize, w: usize, h: usize) -> usize;

fn rotate90(image: &PhotonImage, destination_index: DstIndex) -> PhotonImage {
    let width = image.width() as usize;
    let height = image.height() as usize;
    let source = image.raw_pixels();
    let mut destination = vec![0u8; source.len()];
    for y in 0..height {
        for x in 0..width {
            let source_index = (y * width + x) * 4;
            let target_index = destination_index(x, y, width, height) * 4;
            destination[target_index..target_index + 4]
                .copy_from_slice(&source[source_index..source_index + 4]);
        }
    }
    // INFALLIBLE: The buffer holds exactly width * height RGBA pixels.
    PhotonImage::from_raw_pixels(destination, height as u32, width as u32)
        .expect("rotated pixel buffer matches its dimensions")
}

/// Apply the EXIF orientation found in `original_bytes` to `image`.
pub fn apply_exif_orientation(mut image: PhotonImage, original_bytes: &[u8]) -> PhotonImage {
    match get_exif_orientation(original_bytes) {
        2 => {
            image.fliph();
            image
        }
        3 => {
            image.fliph();
            image.flipv();
            image
        }
        4 => {
            image.flipv();
            image
        }
        5 => {
            let mut rotated = rotate90(&image, |x, y, _w, h| x * h + (h - 1 - y));
            rotated.fliph();
            rotated
        }
        6 => rotate90(&image, |x, y, _w, h| x * h + (h - 1 - y)),
        7 => {
            let mut rotated = rotate90(&image, |x, y, w, h| (w - 1 - x) * h + y);
            rotated.fliph();
            rotated
        }
        8 => rotate90(&image, |x, y, w, h| (w - 1 - x) * h + y),
        _ => image,
    }
}
