use std::io::{Read, Seek, SeekFrom};

const MAX_ENTRY_BYTES: u64 = 8 * 1024 * 1024;
const MAX_ENTRIES: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub enum DictValue {
    Str(String),
    Bytes(Vec<u8>),
}

impl DictValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            DictValue::Str(s) => Some(s),
            DictValue::Bytes(_) => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            DictValue::Bytes(b) => Some(b),
            DictValue::Str(_) => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DictEntry {
    pub key: String,
    pub value: DictValue,
}

fn offset_size(size: u64) -> usize {
    if size > u32::MAX as u64 {
        8
    } else if size > u16::MAX as u64 {
        4
    } else if size > u8::MAX as u64 {
        2
    } else if size > 0 {
        1
    } else {
        0
    }
}

fn read_le_at<R: Read + Seek>(file: &mut R, pos: u64, width: usize) -> Option<u64> {
    if width == 0 || width > 8 {
        return None;
    }
    let mut buf = [0u8; 8];
    file.seek(SeekFrom::Start(pos)).ok()?;
    file.read_exact(&mut buf[..width]).ok()?;
    Some(u64::from_le_bytes(buf))
}

fn read_bytes_at<R: Read + Seek>(file: &mut R, pos: u64, len: u64) -> Option<Vec<u8>> {
    if len > MAX_ENTRY_BYTES {
        return None;
    }
    let len = usize::try_from(len).ok()?;
    let mut buf = vec![0u8; len];
    file.seek(SeekFrom::Start(pos)).ok()?;
    file.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn read_le_slice(data: &[u8], pos: u64, width: usize) -> Option<u64> {
    if width == 0 || width > 8 {
        return None;
    }
    let start = usize::try_from(pos).ok()?;
    let end = start.checked_add(width)?;
    let slice = data.get(start..end)?;
    let mut buf = [0u8; 8];
    buf[..width].copy_from_slice(slice);
    Some(u64::from_le_bytes(buf))
}

pub fn read_superblock_dict<R: Read + Seek>(
    file: &mut R,
    total_size: u64,
    wanted: &[&str],
) -> Option<Vec<DictEntry>> {
    if total_size < 16 {
        return None;
    }

    let width = offset_size(total_size);
    let dict_size = read_le_at(file, total_size - width as u64, width)?;
    if dict_size == 0 || dict_size > total_size {
        return None;
    }

    read_dict(file, dict_size, wanted)
}

fn read_dict<R: Read + Seek>(
    file: &mut R,
    dict_size: u64,
    wanted: &[&str],
) -> Option<Vec<DictEntry>> {
    let width = offset_size(dict_size);
    if width == 0 {
        return None;
    }

    let last_end = read_le_at(file, dict_size - width as u64, width)?;
    if last_end > dict_size {
        return None;
    }

    let table_size = dict_size - last_end;
    if table_size == 0 || !table_size.is_multiple_of(width as u64) {
        return None;
    }

    let count_u64 = table_size / width as u64;
    if count_u64 > (MAX_ENTRIES * 4) as u64 {
        return None;
    }
    let count = count_u64 as usize;

    let mut ends = Vec::with_capacity(count);
    for i in 0..count {
        ends.push(read_le_at(file, last_end + (i * width) as u64, width)?);
    }

    let mut entries = Vec::new();
    let mut prev_end: u64 = 0;
    for (i, &end) in ends.iter().enumerate() {
        let Some(start) = (if i == 0 {
            Some(0)
        } else {
            prev_end.checked_next_multiple_of(8)
        }) else {
            break;
        };
        if end < start || end > last_end {
            break;
        }

        let len = end - start;
        if len > MAX_ENTRY_BYTES {
            break;
        }

        if let Some(bytes) = read_bytes_at(file, start, len) {
            if let Some((key, value)) = parse_entry(&bytes) {
                if key.starts_with("deltas/") {
                    break;
                }
                entries.push(DictEntry { key, value });
            }
        }

        prev_end = end;

        if entries.len() >= MAX_ENTRIES
            || wanted.iter().all(|w| entries.iter().any(|e| e.key == *w))
        {
            break;
        }
    }

    Some(entries)
}

fn parse_entry(entry: &[u8]) -> Option<(String, DictValue)> {
    let size = entry.len() as u64;
    let width = offset_size(size);
    if width == 0 {
        return None;
    }

    let key_end = read_le_slice(entry, size - width as u64, width)?;
    if key_end >= size {
        return None;
    }

    let key = read_string(&entry[..key_end as usize]);
    let value_start = key_end.checked_next_multiple_of(8)?;
    let value_end = size - width as u64;
    if value_start >= value_end {
        return None;
    }

    let variant = entry.get(value_start as usize..value_end as usize)?;
    let (child, type_tag) = split_variant(variant)?;
    match type_tag {
        b"s" => Some((key, DictValue::Str(read_string(child)))),
        b"ay" => Some((key, DictValue::Bytes(child.to_vec()))),
        _ => None,
    }
}

fn split_variant(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let sep = data.iter().rposition(|&b| b == 0)?;
    Some((&data[..sep], &data[sep + 1..]))
}

fn read_string(data: &[u8]) -> String {
    let end = data.iter().position(|&b| b == 0).unwrap_or(data.len());
    String::from_utf8_lossy(&data[..end]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const BUNDLE: &[u8] = &[
        0x66, 0x6c, 0x61, 0x74, 0x70, 0x61, 0x6b, 0x00, 0x01, 0x00, 0x89, 0xe5, 0x00, 0x75,
        0x08, 0x00, 0x72, 0x65, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00, 0x61, 0x70, 0x70, 0x2f,
        0x63, 0x6f, 0x6d, 0x2e, 0x65, 0x78, 0x61, 0x6d, 0x70, 0x6c, 0x65, 0x2e, 0x44, 0x65,
        0x6d, 0x6f, 0x2f, 0x78, 0x38, 0x36, 0x5f, 0x36, 0x34, 0x2f, 0x73, 0x74, 0x61, 0x62,
        0x6c, 0x65, 0x00, 0x00, 0x73, 0x04, 0x00, 0x00, 0x6d, 0x65, 0x74, 0x61, 0x64, 0x61,
        0x74, 0x61, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x5b, 0x41, 0x70, 0x70,
        0x6c, 0x69, 0x63, 0x61, 0x74, 0x69, 0x6f, 0x6e, 0x5d, 0x0a, 0x6e, 0x61, 0x6d, 0x65,
        0x3d, 0x63, 0x6f, 0x6d, 0x2e, 0x65, 0x78, 0x61, 0x6d, 0x70, 0x6c, 0x65, 0x2e, 0x44,
        0x65, 0x6d, 0x6f, 0x0a, 0x00, 0x00, 0x73, 0x09, 0x61, 0x70, 0x70, 0x64, 0x61, 0x74,
        0x61, 0x00, 0x1f, 0x8b, 0x78, 0x6d, 0x6c, 0x2d, 0x64, 0x61, 0x74, 0x61, 0x00, 0x61,
        0x79, 0x08, 0x00, 0x00, 0x69, 0x63, 0x6f, 0x6e, 0x2d, 0x36, 0x34, 0x00, 0x89, 0x50,
        0x4e, 0x47, 0x36, 0x34, 0x00, 0x61, 0x79, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x69, 0x63, 0x6f, 0x6e, 0x2d, 0x31, 0x32, 0x38, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x89, 0x50, 0x4e, 0x47, 0x31, 0x32, 0x38, 0x00, 0x61, 0x79, 0x09, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x64, 0x65, 0x6c, 0x74, 0x61, 0x73, 0x2f, 0x71, 0x75, 0x2f,
        0x61, 0x62, 0x63, 0x2f, 0x30, 0x00, 0x01, 0x44, 0x45, 0x4c, 0x54, 0x41, 0x21, 0x00,
        0x28, 0x79, 0x61, 0x79, 0x29, 0x10, 0x0f, 0x3e, 0x78, 0x8e, 0xa2, 0xc3, 0xe6, 0x74,
        0x61, 0x69, 0x6c, 0xed,
    ];

    fn value<'a>(entries: &'a [DictEntry], key: &str) -> Option<&'a DictValue> {
        entries.iter().find(|e| e.key == key).map(|e| &e.value)
    }

    #[test]
    fn reads_strings_and_byte_arrays_from_bundle_dict() {
        let mut cursor = Cursor::new(BUNDLE);
        let entries = read_superblock_dict(
            &mut cursor,
            BUNDLE.len() as u64,
            &["ref", "appdata", "icon-64", "icon-128"],
        )
        .expect("dict should parse");

        assert_eq!(
            value(&entries, "ref").and_then(DictValue::as_str),
            Some("app/com.example.Demo/x86_64/stable")
        );
        assert_eq!(
            value(&entries, "metadata").and_then(DictValue::as_str),
            Some("[Application]\nname=com.example.Demo\n")
        );
        assert_eq!(
            value(&entries, "appdata").and_then(DictValue::as_bytes),
            Some(&b"\x1f\x8bxml-data"[..])
        );
        assert_eq!(
            value(&entries, "icon-64").and_then(DictValue::as_bytes),
            Some(&b"\x89PNG64"[..])
        );
        assert_eq!(
            value(&entries, "icon-128").and_then(DictValue::as_bytes),
            Some(&b"\x89PNG128"[..])
        );
        assert!(value(&entries, "deltas/qu/abc/0").is_none());
    }

    #[test]
    fn rejects_truncated_input() {
        let mut cursor = Cursor::new(&BUNDLE[..8]);
        assert!(read_superblock_dict(&mut cursor, 8, &["ref"]).is_none());
    }

    #[test]
    fn offset_size_picks_smallest_width() {
        assert_eq!(offset_size(0), 0);
        assert_eq!(offset_size(1), 1);
        assert_eq!(offset_size(255), 1);
        assert_eq!(offset_size(256), 2);
        assert_eq!(offset_size(65_536), 4);
        assert_eq!(offset_size(4_294_967_296), 8);
    }
}
