//! Builds small JPEG and PNG files for tests.
//!
//! The blocks around the picture are valid, but the picture data itself is made up.

/// Picture data with the bytes that look like markers in a real one: a stuffed `FF 00` and a
/// restart marker.
const PICTURE_DATA: &[u8] = &[0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56, 0x78];

/// A JPEG block: marker, length and contents.
pub(crate) fn jpeg_segment(marker: u8, contents: &[u8]) -> Vec<u8> {
    let length = u16::try_from(contents.len() + 2).expect("test block must fit in a JPEG block");
    let mut segment = vec![0xFF, marker];
    segment.extend_from_slice(&length.to_be_bytes());
    segment.extend_from_slice(contents);
    segment
}

/// A JPEG with the given blocks before the picture.
pub(crate) fn jpeg_with_segments(segments: &[Vec<u8>]) -> Vec<u8> {
    let mut jpeg = vec![0xFF, 0xD8];
    jpeg.extend(segments.concat());
    jpeg.extend(jpeg_segment(0xDA, &[1, 1, 0, 0, 63, 0]));
    jpeg.extend_from_slice(PICTURE_DATA);
    jpeg.extend_from_slice(&[0xFF, 0xD9]);
    jpeg
}

/// The JFIF block that most JPEG files start with.
pub(crate) fn jfif_segment() -> Vec<u8> {
    jpeg_segment(0xE0, b"JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00")
}

/// A PNG chunk: length, type, contents and checksum.
pub(crate) fn png_chunk(chunk_type: &[u8; 4], contents: &[u8]) -> Vec<u8> {
    let length = u32::try_from(contents.len()).expect("test chunk must fit in a PNG chunk");
    let typed_contents = [chunk_type.as_slice(), contents].concat();
    let mut chunk = length.to_be_bytes().to_vec();
    chunk.extend_from_slice(&typed_contents);
    chunk.extend_from_slice(&crc32fast::hash(&typed_contents).to_be_bytes());
    chunk
}

/// A PNG with the given chunks before the picture.
pub(crate) fn png_with_chunks(chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend(png_chunk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0]));
    png.extend(chunks.concat());
    png.extend(png_chunk(b"IDAT", PICTURE_DATA));
    png.extend(png_chunk(b"IEND", &[]));
    png
}

/// EXIF data as a camera writes it: the camera's model, the rotation and the text `location`.
pub(crate) fn camera_exif(rotation: u16, is_big_endian: bool) -> Vec<u8> {
    let short = |value: u16| match is_big_endian {
        true => value.to_be_bytes(),
        false => value.to_le_bytes(),
    };
    let long = |value: u32| match is_big_endian {
        true => value.to_be_bytes(),
        false => value.to_le_bytes(),
    };
    [
        if is_big_endian { b"MM" } else { b"II" }.as_slice(),
        &short(42),
        &long(8), // where the list of fields starts
        &short(2),
        // Model: 8 characters, which are stored after the list.
        &short(0x0110),
        &short(2),
        &long(8),
        &long(38),
        // Orientation: one short number, stored in the field itself.
        &short(0x0112),
        &short(3),
        &long(1),
        &short(rotation),
        &short(0),
        &long(0), // no more lists
        b"location",
    ]
    .concat()
}

/// EXIF data with a rotation and nothing else.
pub(crate) fn rotation_only_exif(rotation: u8) -> Vec<u8> {
    [
        b"MM\0\x2A\0\0\0\x08".as_slice(),
        b"\0\x01",
        b"\x01\x12\0\x03\0\0\0\x01\0",
        &[rotation],
        b"\0\0",
        b"\0\0\0\0",
    ]
    .concat()
}
