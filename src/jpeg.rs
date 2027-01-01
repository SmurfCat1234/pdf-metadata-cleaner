//! Removes metadata segments from a JPEG stream without re-encoding the image.

/// Returns the JPEG without its metadata segments, or `None` if there is nothing
/// to remove or the data is not a JPEG this function understands.
///
/// Removed: APP1 (EXIF, XMP), APP3-APP13 (including APP11 JUMBF/C2PA and APP13
/// IPTC), APP15 and comments. Kept: APP0 (JFIF), APP2 when it is an ICC
/// profile, and APP14 (Adobe colour transform), which affect how pixels look.
pub fn strip(data: &[u8]) -> Option<Vec<u8>> {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut output = vec![0xFF, 0xD8];
    let mut position = 2;
    let mut removed = false;
    while position + 4 <= data.len() {
        if data[position] != 0xFF {
            return None;
        }
        let marker = data[position + 1];
        if marker == 0xFF {
            position += 1;
            continue;
        }
        // Start of scan: the rest is image data.
        if marker == 0xDA {
            break;
        }
        let length = usize::from(u16::from_be_bytes([data[position + 2], data[position + 3]]));
        let end = position + 2 + length;
        if length < 2 || end > data.len() {
            return None;
        }
        let drop = match marker {
            0xE0 | 0xEE => false,
            0xE2 => !data[position + 4..end].starts_with(b"ICC_PROFILE\0"),
            0xE1..=0xEF | 0xFE => true,
            _ => false,
        };
        if drop {
            removed = true;
        } else {
            output.extend_from_slice(&data[position..end]);
        }
        position = end;
    }
    output.extend_from_slice(&data[position..]);
    removed.then_some(output)
}

#[cfg(test)]
mod tests {
    use super::strip;

    #[test]
    fn removes_exif_and_keeps_scan_data() {
        let jpeg = b"\xFF\xD8\xFF\xE1\x00\x06GPS!\xFF\xDA\x00\x02pixels\xFF\xD9";
        assert_eq!(
            strip(jpeg).unwrap(),
            b"\xFF\xD8\xFF\xDA\x00\x02pixels\xFF\xD9"
        );
    }

    #[test]
    fn leaves_clean_or_broken_data_alone() {
        assert_eq!(strip(b"\xFF\xD8\xFF\xDA\x00\x02x\xFF\xD9"), None);
        assert_eq!(strip(b"\xFF\xD8\xFF\xE1\xFF\xFFshort"), None);
        assert_eq!(strip(b"not a jpeg"), None);
    }
}
