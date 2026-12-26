//! Removes location, camera and text data (such as EXIF, XMP and IPTC) from photos in memory,
//! before they are encrypted. The rotation and the colour profile are kept, because the photo
//! looks wrong without them.
//!
//! JPEG and PNG files are recognised by their first bytes, not by their name. The file on disk
//! is never changed.

use zeroize::Zeroizing;

const JPEG_START: &[u8] = &[0xFF, 0xD8, 0xFF];
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// What an APP1 block with EXIF data starts with.
const EXIF_PREFIX: &[u8] = b"Exif\0\0";
/// What an APP0 block with the pixel shape starts with.
const JFIF_PREFIX: &[u8] = b"JFIF\0";
/// The length of EXIF data that has a rotation and nothing else.
const ROTATION_ONLY_LENGTH: usize = 26;
/// APP blocks with metadata, and what they start with. The names are from ExifTool's list:
/// <https://exiftool.org/TagNames/JPEG.html>
const METADATA_PREFIXES: &[(u8, &[u8])] = &[
    (0xE0, b"JFXX\0"), // a preview
    (0xE3, b"Meta\0\0"),
    (0xE3, b"META\0\0"),
    (0xE3, b"Exif\0\0"),
    (0xE5, b"RMETA\0"),
    (0xE6, b"GoPro\0"),
    (0xE7, b"PENTAX \0"),
    (0xE7, b"RICOH\0"),
    (0xE7, b"HUAWEI\0\0"),
    (0xE7, b"\x1AQualcomm Camera Attributes"),
    (0xE7, b"DJI-DBG\0"),
    (0xE8, b"SEAL\0"), // who made the photo
    (0xE9, b"SEAL\0"),
    (0xE9, b"Media Jukebox\0"),
    (0xEA, b"UNICODE\0"), // a comment
    (0xEB, b"JP"),        // who made the photo, and how (C2PA)
];

/// A photo that is ready to be encrypted.
pub(crate) struct StrippedImage {
    /// The photo without metadata, or the original bytes if it couldn't be read.
    pub(crate) bytes: Zeroizing<Vec<u8>>,
    /// The photo couldn't be read, so any metadata is still in it.
    pub(crate) metadata_kept: bool,
}

/// Returns `true` if the file starts like a JPEG or PNG.
pub(crate) fn is_image_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(JPEG_START) || bytes.starts_with(PNG_SIGNATURE)
}

/// Removes the metadata from a JPEG or PNG. Other files are returned as they are.
///
/// A photo that can't be read all the way to its picture data is also returned as it is, with
/// `metadata_kept` set. Losing the photo would be worse than keeping its metadata.
pub(crate) fn strip_exif(bytes: Zeroizing<Vec<u8>>) -> StrippedImage {
    let stripped = if bytes.starts_with(JPEG_START) {
        strip_jpeg_metadata(&bytes)
    } else if bytes.starts_with(PNG_SIGNATURE) {
        strip_png_metadata(&bytes)
    } else {
        return StrippedImage {
            bytes,
            metadata_kept: false,
        };
    };
    match stripped {
        Some(stripped) => StrippedImage {
            bytes: stripped,
            metadata_kept: false,
        },
        None => StrippedImage {
            bytes,
            metadata_kept: true,
        },
    }
}

/// Returns `true` if a JPEG block has location, camera or text data, or a preview.
///
/// Unknown blocks don't count, because some cameras and programs save data in them that the user
/// needs. In the blocks where metadata normally is, they do count.
fn is_jpeg_metadata(marker: u8, contents: &[u8]) -> bool {
    match marker {
        // Canon's oldest camera data.
        0xE0 if contents.get(6..14) == Some(b"HEAPJPGM") => true,
        // EXIF, XMP and others. FLIR and Parrot save temperatures here.
        0xE1 => !contents.starts_with(b"FLIR\0") && !contents.starts_with(b"PARROT\0"),
        // Previews and more pictures. InfiRay marks photos with temperatures here.
        0xE2 => !contents.starts_with(b"ICC_PROFILE\0") && contents.get(4..10) != Some(b"IJPEG\0"),
        // Picture info, IPTC and comments.
        0xEC | 0xED | 0xFE => true,
        _ => METADATA_PREFIXES
            .iter()
            .any(|&(app, prefix)| marker == app && contents.starts_with(prefix)),
    }
}

/// Copies a JPEG without its metadata, except for the rotation.
///
/// Everything from the picture data on is copied unchanged. Returns `None` if the blocks before
/// it can't be read.
fn strip_jpeg_metadata(bytes: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let mut stripped = reserve_for_stripped(bytes);
    stripped.extend_from_slice(bytes.get(..2)?);
    let mut position = 2;
    let mut has_rotation = false;

    loop {
        if *bytes.get(position)? != 0xFF {
            return None;
        }
        // The format allows any number of extra FF bytes before a marker.
        while *bytes.get(position)? == 0xFF {
            position += 1;
        }
        let marker = bytes[position];
        position += 1;

        match marker {
            // Not a marker, or the end of the file before there was a picture.
            0x00 | 0xD9 => return None,
            // These have no length and no contents.
            0x01 | 0xD0..=0xD8 => {
                stripped.extend_from_slice(&[0xFF, marker]);
                continue;
            }
            _ => {}
        }

        // The length includes its own two bytes.
        let length = u16::from_be_bytes(bytes.get(position..position + 2)?.try_into().ok()?);
        let segment_end = position + usize::from(length);
        let contents = bytes.get(position + 2..segment_end)?;

        // The picture data comes right after this segment.
        if marker == 0xDA {
            bytes.get(segment_end)?;
            stripped.extend_from_slice(&[0xFF, marker]);
            stripped.extend_from_slice(&bytes[position..]);
            return Some(stripped);
        }

        if marker == 0xE0 && contents.starts_with(JFIF_PREFIX) && contents.len() > 14 {
            // The first 12 bytes are the pixel shape. Then come the width and height of a preview,
            // and the preview.
            stripped.extend_from_slice(&[0xFF, marker, 0, 16]);
            stripped.extend_from_slice(&contents[..12]);
            stripped.extend_from_slice(&[0, 0]);
        } else if !is_jpeg_metadata(marker, contents) {
            stripped.extend_from_slice(&[0xFF, marker]);
            stripped.extend_from_slice(&bytes[position..segment_end]);
        } else if marker == 0xE1
            && !has_rotation
            && let Some(rotation) = contents.strip_prefix(EXIF_PREFIX).and_then(read_rotation)
        {
            let exif = [EXIF_PREFIX, &rotation_only_exif(rotation)].concat();
            stripped.extend_from_slice(&[0xFF, marker, 0, exif.len() as u8 + 2]);
            stripped.extend_from_slice(&exif);
            has_rotation = true;
        }
        position = segment_end;
    }
}

/// Copies a PNG without the chunks for EXIF, text, time and origin (`caBX`), except for the
/// rotation. The colour profile has a chunk of its own.
///
/// Unknown chunks are kept, because some programs save their own work in them.
///
/// Returns `None` if the chunks can't be read all the way to the last one.
fn strip_png_metadata(bytes: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let mut stripped = reserve_for_stripped(bytes);
    stripped.extend_from_slice(PNG_SIGNATURE);
    let mut position = PNG_SIGNATURE.len();
    let mut has_rotation = false;

    loop {
        let length = u32::from_be_bytes(bytes.get(position..position + 4)?.try_into().ok()?);
        let chunk_type = bytes.get(position + 4..position + 8)?;
        // Length, type and checksum take 4 bytes each.
        let chunk_end = position.checked_add(length as usize)?.checked_add(12)?;
        let chunk = bytes.get(position..chunk_end)?;

        match chunk_type {
            b"IEND" => {
                stripped.extend_from_slice(&bytes[position..]);
                return Some(stripped);
            }
            b"eXIf" | b"tEXt" | b"iTXt" | b"zTXt" | b"tIME" | b"caBX" => {
                // If the length is wrong, there can be picture data in the chunk.
                let (length_type_contents, checksum) = chunk.split_at(chunk.len() - 4);
                if crc32fast::hash(&length_type_contents[4..]).to_be_bytes() != checksum {
                    return None;
                }
                if chunk_type == b"eXIf"
                    && !has_rotation
                    && let Some(rotation) = read_rotation(&length_type_contents[8..])
                {
                    let exif = rotation_only_exif(rotation);
                    let type_and_contents = [chunk_type, &exif].concat();
                    let checksum = crc32fast::hash(&type_and_contents);
                    stripped.extend_from_slice(&(exif.len() as u32).to_be_bytes());
                    stripped.extend_from_slice(&type_and_contents);
                    stripped.extend_from_slice(&checksum.to_be_bytes());
                    has_rotation = true;
                }
            }
            _ => stripped.extend_from_slice(chunk),
        }
        position = chunk_end;
    }
}

/// Reserves enough space for a photo without metadata, so it is never moved in memory: the old
/// copy wouldn't be wiped. The new EXIF block can be larger than the one it replaces.
fn reserve_for_stripped(bytes: &[u8]) -> Zeroizing<Vec<u8>> {
    Zeroizing::new(Vec::with_capacity(bytes.len() + ROTATION_ONLY_LENGTH))
}

/// Finds the rotation in EXIF data: a number from 1 to 8.
fn read_rotation(exif: &[u8]) -> Option<u8> {
    const ROTATION_FIELD: u16 = 0x0112;
    const SHORT_NUMBER: u16 = 3;
    const FIELD_LENGTH: usize = 12;

    let is_big_endian = match exif.get(..4)? {
        b"MM\0\x2A" => true,
        b"II\x2A\0" => false,
        _ => return None,
    };
    let read_short = |offset: usize| {
        let bytes = exif.get(offset..offset.checked_add(2)?)?.try_into().ok()?;
        Some(if is_big_endian {
            u16::from_be_bytes(bytes)
        } else {
            u16::from_le_bytes(bytes)
        })
    };
    let read_long = |offset: usize| {
        let bytes = exif.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
        Some(if is_big_endian {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        })
    };

    let field_count_start = read_long(4)? as usize;
    let field_count = usize::from(read_short(field_count_start)?);
    // Reading the count worked, so its end is inside the data.
    let fields = exif[field_count_start + 2..].len() / FIELD_LENGTH;
    (0..field_count.min(fields))
        .map(|index| field_count_start + 2 + index * FIELD_LENGTH)
        .find(|&field| {
            read_short(field) == Some(ROTATION_FIELD)
                && read_short(field + 2) == Some(SHORT_NUMBER)
                && read_long(field + 4) == Some(1)
        })
        .and_then(|field| u8::try_from(read_short(field + 8)?).ok())
        .filter(|rotation| (1..=8).contains(rotation))
}

/// Writes EXIF data that has a rotation and nothing else.
fn rotation_only_exif(rotation: u8) -> [u8; ROTATION_ONLY_LENGTH] {
    let mut exif = *b"MM\0\x2A\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\0\0\0\0\0\0\0";
    exif[19] = rotation;
    exif
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{PNG_SIGNATURE, is_image_magic};
    use crate::storage::pipeline::test_images::{
        camera_exif, jfif_segment, jpeg_segment, jpeg_with_segments, png_chunk, png_with_chunks,
        rotation_only_exif,
    };

    /// Returns the photo after `strip_exif`, and whether its metadata was kept.
    fn strip(photo: Vec<u8>) -> (Vec<u8>, bool) {
        let result = super::strip_exif(photo.into());
        (result.bytes.to_vec(), result.metadata_kept)
    }

    #[test]
    fn test_is_image_magic_detects_jpeg() {
        assert!(is_image_magic(&[0xFF, 0xD8, 0xFF, 0xE1]));
    }

    #[test]
    fn test_is_image_magic_detects_png() {
        assert!(is_image_magic(&[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A
        ]));
    }

    #[test]
    fn test_is_image_magic_rejects_other_files() {
        assert!(!is_image_magic(b"hello world"));
        assert!(!is_image_magic(&[0xFF, 0xD8, 0x00, 0x00]));
    }

    #[test]
    fn test_strip_exif_passthrough_for_unknown_format() {
        let (bytes, metadata_kept) = strip(b"not an image".to_vec());
        assert_eq!(bytes, b"not an image");
        assert!(!metadata_kept);
    }

    #[test]
    fn test_strip_exif_jpeg_removes_known_metadata() {
        let picture_blocks = [
            jfif_segment(),
            jpeg_segment(0xEE, b"Adobe\0\x64\0\0\0\0\x01"),
            jpeg_segment(0xDB, &[1; 65]),
        ];
        let mut segments = picture_blocks.to_vec();
        for (marker, contents) in [
            (0xE0, &b"JFXX\0\x10thumbnail"[..]),
            (0xE0, b"II\x1A\0\0\0HEAPJPGMcamera"),
            (0xE1, b"Exif\0\0location"),
            (0xE1, b"http://ns.adobe.com/xap/1.0/\0location"),
            (0xE1, b"unknown location"),
            (0xE2, b"MPF\0other"),
            (0xE3, b"Meta\0\0camera"),
            (0xE5, b"RMETA\0location"),
            (0xE6, b"GoPro\0location"),
            (0xE7, b"PENTAX \0camera"),
            (0xE9, b"Media Jukebox\0places"),
            (0xEA, b"UNICODE\0comment"),
            (0xEB, b"JP\0\x01location"),
            (0xEC, b"[picture info]camera"),
            (0xED, b"Photoshop 3.0\0location"),
            (0xFE, b"location"),
        ] {
            segments.insert(1, jpeg_segment(marker, contents));
        }

        let (bytes, metadata_kept) = strip(jpeg_with_segments(&segments));

        assert_eq!(bytes, jpeg_with_segments(&picture_blocks));
        assert!(!metadata_kept);
    }

    /// Thermal cameras save the temperatures in blocks of their own. Without them, only the
    /// picture of the temperatures is left.
    #[test]
    fn test_strip_exif_jpeg_keeps_thermal_data_and_unknown_blocks() {
        let photo = jpeg_with_segments(&[
            jpeg_segment(0xE1, b"FLIR\0temperatures"),
            jpeg_segment(0xE1, b"PARROT\0II\x2A\0temperatures"),
            jpeg_segment(0xE2, b"\x01\x02\x03\x04IJPEG\0version"),
            jpeg_segment(0xE3, &[0x55; 5000]),
            jpeg_segment(0xE4, b"\xAA\x55\x12\x06settings"),
            jpeg_segment(0xE5, b"calibration"),
            jpeg_segment(0xEF, b"unknown"),
        ]);

        let (bytes, metadata_kept) = strip(photo.clone());

        assert_eq!(bytes, photo);
        assert!(!metadata_kept);
    }

    /// The small preview can show what was cropped away in the photo itself.
    #[test]
    fn test_strip_exif_jpeg_removes_the_preview_in_the_jfif_block() {
        let with_preview = b"JFIF\0\x01\x01\0\0\x01\0\x01\x02\x01preview";
        let photo = jpeg_with_segments(&[jpeg_segment(0xE0, with_preview)]);

        assert_eq!(strip(photo).0, jpeg_with_segments(&[jfif_segment()]));
    }

    /// When a list of bytes grows past its reserved space, it is moved and the old copy isn't
    /// wiped. It then gets twice the space.
    #[test]
    fn test_strip_exif_never_moves_the_photo_in_memory() {
        // Without the number of the next list, which some programs leave out.
        let smallest_exif = &rotation_only_exif(6)[..22];
        for photo in [
            jpeg_with_segments(&[jpeg_exif(smallest_exif)]),
            png_with_chunks(&[png_chunk(b"eXIf", smallest_exif)]),
        ] {
            let result = super::strip_exif(photo.clone().into());
            assert!(result.bytes.len() > photo.len());
            assert!(result.bytes.capacity() < 2 * photo.len());
        }
    }

    #[test]
    fn test_strip_exif_png_removes_metadata_and_keeps_other_chunks() {
        let other_chunks = [
            png_chunk(b"gAMA", &[0, 0, 0xB1, 0x8F]),
            // Some programs save their own work in chunks like this one.
            png_chunk(b"mkTS", b"layers"),
        ];
        let mut chunks = other_chunks.to_vec();
        for chunk_type in [b"eXIf", b"tEXt", b"iTXt", b"zTXt", b"tIME", b"caBX"] {
            chunks.insert(1, png_chunk(chunk_type, b"location"));
        }

        let (bytes, metadata_kept) = strip(png_with_chunks(&chunks));

        assert_eq!(bytes, png_with_chunks(&other_chunks));
        assert!(!metadata_kept);
    }

    fn jpeg_exif(exif: &[u8]) -> Vec<u8> {
        jpeg_segment(0xE1, &[b"Exif\0\0", exif].concat())
    }

    #[test]
    fn test_strip_exif_keeps_every_rotation_in_both_byte_orders() {
        for rotation in 1..=8u8 {
            for is_big_endian in [true, false] {
                let exif = camera_exif(rotation.into(), is_big_endian);
                let kept = rotation_only_exif(rotation);

                let (jpeg, _) = strip(jpeg_with_segments(&[jpeg_exif(&exif)]));
                assert_eq!(jpeg, jpeg_with_segments(&[jpeg_exif(&kept)]));

                let (png, _) = strip(png_with_chunks(&[png_chunk(b"eXIf", &exif)]));
                assert_eq!(png, png_with_chunks(&[png_chunk(b"eXIf", &kept)]));
            }
        }
    }

    #[test]
    fn test_strip_exif_uses_only_the_first_rotation() {
        let photo = jpeg_with_segments(&[
            jpeg_exif(&camera_exif(6, true)),
            jpeg_exif(&camera_exif(3, true)),
        ]);
        assert_eq!(
            strip(photo).0,
            jpeg_with_segments(&[jpeg_exif(&rotation_only_exif(6))])
        );
    }

    #[test]
    fn test_strip_exif_drops_exif_without_a_usable_rotation() {
        let valid = camera_exif(6, true);
        for exif in [
            camera_exif(0, true),
            camera_exif(9, true),
            valid[..30].to_vec(),
            [b"MM\0\x2A", &[0xFF; 20][..]].concat(),
            b"location".to_vec(),
        ] {
            let (bytes, metadata_kept) = strip(jpeg_with_segments(&[jpeg_exif(&exif)]));
            assert_eq!(bytes, jpeg_with_segments(&[]));
            assert!(!metadata_kept);
        }
    }

    #[test]
    fn test_strip_exif_keeps_only_the_colour_profile_of_app2() {
        let profile = jpeg_segment(0xE2, b"ICC_PROFILE\0\x01\x01profile");
        let photo = jpeg_with_segments(&[jpeg_segment(0xE2, b"MPF\0other"), profile.clone()]);
        assert_eq!(strip(photo).0, jpeg_with_segments(&[profile]));
    }

    #[test]
    fn test_strip_exif_keeps_data_after_the_picture() {
        for photo in [jpeg_with_segments(&[]), png_with_chunks(&[])] {
            let with_more = [photo, b"more".to_vec()].concat();
            assert_eq!(strip(with_more.clone()).0, with_more);
        }
    }

    #[test]
    fn test_strip_exif_unreadable_photo_keeps_original_bytes() {
        let location = || jpeg_segment(0xE1, b"Exif\0\0location");
        let only_metadata = [vec![0xFF, 0xD8], location(), vec![0xFF, 0xD9]].concat();
        let mut chunk_too_long = png_with_chunks(&[png_chunk(b"tEXt", b"location")]);
        chunk_too_long[33..37].copy_from_slice(&[0xFF; 4]);
        // The text chunk is 20 bytes and the picture chunk after it is 20 bytes.
        let mut chunk_over_picture = png_with_chunks(&[png_chunk(b"tEXt", b"location")]);
        chunk_over_picture[33..37].copy_from_slice(&28u32.to_be_bytes());
        let mut cut_before_picture_data = jpeg_with_segments(&[location()]);
        cut_before_picture_data.truncate(cut_before_picture_data.len() - 10);

        for (problem, photo) in [
            ("no picture", only_metadata),
            ("only the first bytes", vec![0xFF, 0xD8, 0xFF]),
            ("only fill bytes", [&[0xFF, 0xD8][..], &[0xFF; 9]].concat()),
            (
                "bytes between two blocks",
                jpeg_with_segments(&[location(), vec![0x00, 0x00]]),
            ),
            (
                "a block shorter than its own length",
                jpeg_with_segments(&[vec![0xFF, 0xE1, 0x00, 0x01], location()]),
            ),
            ("only a PNG signature", PNG_SIGNATURE.to_vec()),
            ("a PNG chunk that is too long", chunk_too_long),
            ("a PNG chunk that covers the picture", chunk_over_picture),
            ("cut off before the picture data", cut_before_picture_data),
        ] {
            let (bytes, metadata_kept) = strip(photo.clone());
            assert_eq!(bytes, photo, "{problem}");
            assert!(metadata_kept, "{problem}");
        }
    }

    proptest! {
        /// However a photo is damaged, it comes back unchanged or with its picture intact.
        #[test]
        fn prop_strip_exif_never_loses_the_picture(
            is_png in any::<bool>(),
            location in proptest::collection::vec(any::<u8>(), 0..64),
            changes in proptest::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..4),
            cut in any::<prop::sample::Index>(),
            is_cut in any::<bool>(),
        ) {
            let mut photo = if is_png {
                png_with_chunks(&[png_chunk(b"eXIf", &camera_exif(6, true)), png_chunk(b"tEXt", &location)])
            } else {
                jpeg_with_segments(&[jpeg_exif(&camera_exif(6, true)), jpeg_segment(0xE1, &location)])
            };
            let picture_length = if is_png {
                png_with_chunks(&[]).len() - png_with_chunks(&[]).windows(4).position(|name| name == b"IDAT").unwrap() + 4
            } else {
                jpeg_with_segments(&[]).len() - 2
            };
            let picture_start = photo.len() - picture_length;
            for (index, value) in changes {
                photo[index.index(picture_start)] = value;
            }
            if is_cut {
                photo.truncate(cut.index(photo.len()));
            }

            let (bytes, metadata_kept) = strip(photo.clone());

            if metadata_kept {
                prop_assert_eq!(bytes, photo);
            } else {
                let picture = &photo[picture_start.min(photo.len())..];
                prop_assert!(bytes.ends_with(picture));
            }
        }
    }
}
