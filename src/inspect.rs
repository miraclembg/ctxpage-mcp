use crate::types::FormatKind;
use flate2::read::ZlibDecoder;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

pub struct InspectedDocument {
    pub format: FormatKind,
    pub text: String,
}

/// Detect and inspect binary SQLite 3, Apache Parquet, or PDF files in pure safe Rust.
/// Returns `Ok(None)` for non-matching files (plain text, `.gz`, JSON, HAR, etc.).
pub fn try_inspect_binary_file(
    path: &Path,
    max_bytes: usize,
) -> Result<Option<InspectedDocument>, String> {
    let mut file =
        File::open(path).map_err(|e| format!("Failed to open file {}: {e}", path.display()))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("Failed to stat file {}: {e}", path.display()))?
        .len();

    let mut head = [0u8; 64];
    let n = read_up_to(&mut file, &mut head)
        .map_err(|e| format!("Failed to read header of {}: {e}", path.display()))?;
    let prefix = &head[..n];

    if prefix.len() >= 16 && &prefix[..16] == b"SQLite format 3\0" {
        let text = inspect_sqlite(&mut file, file_len, path)?;
        return Ok(Some(InspectedDocument {
            format: FormatKind::Sqlite,
            text,
        }));
    }

    if prefix.len() >= 4 && &prefix[..4] == b"PAR1" && file_len >= 12 {
        let text = inspect_parquet(&mut file, file_len, max_bytes, path)?;
        return Ok(Some(InspectedDocument {
            format: FormatKind::Parquet,
            text,
        }));
    }

    if prefix.windows(5).any(|w| w == b"%PDF-") {
        let text = inspect_pdf(&mut file, file_len, max_bytes, path)?;
        return Ok(Some(InspectedDocument {
            format: FormatKind::Pdf,
            text,
        }));
    }

    Ok(None)
}

fn read_up_to<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match reader.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

// ============================================================================
// Pure-Rust SQLite 3 read-only schema & sample-row inspector
// ============================================================================

#[derive(Debug, Clone)]
enum SqliteValue {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
    Blob(usize),
}

impl SqliteValue {
    fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            _ => None,
        }
    }

    fn display_compact(&self) -> String {
        match self {
            Self::Null => "NULL".to_string(),
            Self::Int(v) => v.to_string(),
            Self::Float(v) => format!("{v}"),
            Self::Text(s) => {
                let single: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
                let clipped: String = if single.chars().count() > 80 {
                    format!("{}...", single.chars().take(80).collect::<String>())
                } else {
                    single
                };
                format!("\"{clipped}\"")
            }
            Self::Blob(len) => format!("<BLOB {len}B>"),
        }
    }
}

fn inspect_sqlite(file: &mut File, file_len: u64, path: &Path) -> Result<String, String> {
    if file_len < 100 {
        return Err(format!(
            "SQLite file {} is truncated (<100 bytes)",
            path.display()
        ));
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("SQLite seek failed: {e}"))?;
    let mut hdr = [0u8; 100];
    file.read_exact(&mut hdr)
        .map_err(|e| format!("Failed to read SQLite header: {e}"))?;

    let raw_ps = u16::from_be_bytes([hdr[16], hdr[17]]);
    let page_size: usize = if raw_ps == 1 { 65_536 } else { raw_ps as usize };
    if page_size < 512 || !page_size.is_power_of_two() {
        return Err(format!("Invalid SQLite page size: {page_size}"));
    }

    let reserved = hdr[20] as usize;
    let usable_size = page_size
        .checked_sub(reserved)
        .filter(|&u| u >= 480)
        .ok_or_else(|| format!("Invalid SQLite usable page size (reserved={reserved})"))?;

    let header_pages = u32::from_be_bytes([hdr[28], hdr[29], hdr[30], hdr[31]]);
    let total_pages = if header_pages > 0 {
        header_pages
    } else {
        (file_len / page_size as u64) as u32
    };
    let encoding_code = u32::from_be_bytes([hdr[56], hdr[57], hdr[58], hdr[59]]);
    let encoding_name = match encoding_code {
        1 => "UTF-8",
        2 => "UTF-16le",
        3 => "UTF-16be",
        _ => "unknown",
    };
    let user_version = u32::from_be_bytes([hdr[60], hdr[61], hdr[62], hdr[63]]);
    let ver_num = u32::from_be_bytes([hdr[96], hdr[97], hdr[98], hdr[99]]);
    let ver_str = format!(
        "{}.{}.{}",
        ver_num / 1_000_000,
        (ver_num / 1_000) % 1_000,
        ver_num % 1_000
    );

    let schema_rows =
        read_table_btree_records(file, 1, page_size, usable_size, encoding_code, 500, 256)?;

    let wal_note = {
        let mut wal_os = path.as_os_str().to_os_string();
        wal_os.push("-wal");
        let wal_path = std::path::PathBuf::from(wal_os);
        std::fs::metadata(&wal_path)
            .ok()
            .filter(|m| m.is_file() && m.len() > 32)
            .map(|m| {
                format!(
                    ", wal_bytes={} (uncheckpointed WAL present; showing main database file)",
                    m.len()
                )
            })
            .unwrap_or_default()
    };

    let mut out = format!(
        "SQLite 3 database (file_bytes={file_len}, pages={total_pages}, page_size={page_size}, encoding={encoding_name}, sqlite_version={ver_str}, user_version={user_version}{wal_note})\n"
    );

    if schema_rows.is_empty() {
        out.push_str("\nNo schema objects found in sqlite_schema.\n");
        return Ok(out);
    }

    for (_, row) in &schema_rows {
        let obj_type = row
            .first()
            .and_then(SqliteValue::as_text)
            .unwrap_or("object");
        let name = row.get(1).and_then(SqliteValue::as_text).unwrap_or("");
        let tbl_name = row.get(2).and_then(SqliteValue::as_text).unwrap_or("");
        let rootpage = row.get(3).and_then(SqliteValue::as_int).unwrap_or(0);
        let sql = row.get(4).and_then(SqliteValue::as_text).unwrap_or("");

        if obj_type == "table"
            && let Ok(rp) = u32::try_from(rootpage)
            && rp > 0
        {
            let (row_count, exact) =
                count_table_rows(file, rp, page_size, 512).unwrap_or((0, false));
            let count_str = if exact {
                format!("{row_count}")
            } else {
                format!(">={row_count}")
            };
            out.push_str(&format!(
                "\n## table {name} (rows={count_str}, rootpage={rp})\n"
            ));
            if !sql.is_empty() {
                out.push_str(sql.trim());
                out.push_str(";\n");
            }
            if let Ok(samples) =
                read_table_btree_records(file, rp, page_size, usable_size, encoding_code, 3, 64)
                && !samples.is_empty()
            {
                out.push_str(&format!("Sample rows ({}):\n", samples.len()));
                for (i, (rowid, sample)) in samples.iter().enumerate() {
                    let cols: Vec<String> = sample
                        .iter()
                        .take(16)
                        .map(SqliteValue::display_compact)
                        .collect();
                    match rowid {
                        Some(rid) => out.push_str(&format!(
                            "  row[{}] (rowid={rid}): {}\n",
                            i + 1,
                            cols.join(" | ")
                        )),
                        None => out.push_str(&format!("  row[{}]: {}\n", i + 1, cols.join(" | "))),
                    }
                }
            }
        } else {
            let target_note = if !tbl_name.is_empty() && tbl_name != name {
                format!(" on {tbl_name}")
            } else {
                String::new()
            };
            out.push_str(&format!(
                "\n## {obj_type} {name}{target_note} (rootpage={rootpage})\n"
            ));
            if !sql.is_empty() {
                out.push_str(sql.trim());
                out.push_str(";\n");
            }
        }
    }

    Ok(out)
}

fn read_sqlite_page(file: &mut File, page_no: u32, page_size: usize) -> Result<Vec<u8>, String> {
    if page_no == 0 {
        return Err("Invalid SQLite page number 0".to_string());
    }
    let offset = (page_no as u64 - 1)
        .checked_mul(page_size as u64)
        .ok_or_else(|| "SQLite page offset overflow".to_string())?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("SQLite seek page {page_no} failed: {e}"))?;
    let mut buf = vec![0u8; page_size];
    let n = read_up_to(file, &mut buf)
        .map_err(|e| format!("SQLite read page {page_no} failed: {e}"))?;
    buf.truncate(n);
    Ok(buf)
}

fn count_table_rows(
    file: &mut File,
    root_page: u32,
    page_size: usize,
    max_pages: usize,
) -> Result<(usize, bool), String> {
    let mut visited: HashSet<u32> = HashSet::new();
    let mut stack = vec![root_page];
    let mut count = 0usize;
    let mut exact = true;

    while let Some(page_no) = stack.pop() {
        if !visited.insert(page_no) {
            continue;
        }
        if visited.len() > max_pages {
            exact = false;
            break;
        }
        let page = read_sqlite_page(file, page_no, page_size)?;
        let hdr_off = if page_no == 1 { 100 } else { 0 };
        if page.len() < hdr_off + 8 {
            continue;
        }
        let ptype = page[hdr_off];
        let cell_count = u16::from_be_bytes([page[hdr_off + 3], page[hdr_off + 4]]) as usize;
        match ptype {
            // Leaf table B-tree (0x0d) or leaf index / WITHOUT ROWID B-tree (0x0a)
            0x0d | 0x0a => {
                count = count.saturating_add(cell_count);
            }
            // Interior table B-tree (0x05) or interior index / WITHOUT ROWID B-tree (0x02)
            0x05 | 0x02 => {
                if ptype == 0x02 {
                    // Index B-tree interior pages also store actual key records.
                    count = count.saturating_add(cell_count);
                }
                if page.len() < hdr_off + 12 {
                    continue;
                }
                let right_child = u32::from_be_bytes([
                    page[hdr_off + 8],
                    page[hdr_off + 9],
                    page[hdr_off + 10],
                    page[hdr_off + 11],
                ]);
                if right_child > 0 {
                    stack.push(right_child);
                }
                let ptr_base = hdr_off + 12;
                for i in (0..cell_count).rev() {
                    let p_off = ptr_base + i * 2;
                    if p_off + 2 > page.len() {
                        break;
                    }
                    let cell_off = u16::from_be_bytes([page[p_off], page[p_off + 1]]) as usize;
                    if cell_off + 4 <= page.len() {
                        let left_child = u32::from_be_bytes([
                            page[cell_off],
                            page[cell_off + 1],
                            page[cell_off + 2],
                            page[cell_off + 3],
                        ]);
                        if left_child > 0 {
                            stack.push(left_child);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    Ok((count, exact))
}

type SqliteRow = (Option<i64>, Vec<SqliteValue>);

struct SqlitePageLayout {
    page_size: usize,
    usable_size: usize,
    max_local: usize,
    min_local: usize,
}

fn read_sqlite_cell_payload(
    file: &mut File,
    page: &[u8],
    pos: usize,
    payload_size_u64: u64,
    layout: &SqlitePageLayout,
) -> Option<Vec<u8>> {
    let payload_size = usize::try_from(payload_size_u64)
        .unwrap_or(usize::MAX)
        .min(2 * 1024 * 1024);
    let local_len = if payload_size <= layout.max_local {
        payload_size
    } else {
        let m = layout.usable_size.saturating_sub(4).max(1);
        let k = layout.min_local + ((payload_size.saturating_sub(layout.min_local)) % m);
        if k <= layout.max_local {
            k
        } else {
            layout.min_local
        }
    };
    let local_end = pos.checked_add(local_len)?;
    if local_end > page.len() {
        return None;
    }
    let mut payload = Vec::with_capacity(payload_size.min(local_len.saturating_add(4096)));
    payload.extend_from_slice(&page[pos..local_end]);

    if payload_size > local_len
        && let Some(ov_end) = local_end.checked_add(4)
        && ov_end <= page.len()
    {
        let mut ov_page = u32::from_be_bytes([
            page[local_end],
            page[local_end + 1],
            page[local_end + 2],
            page[local_end + 3],
        ]);
        let mut ov_visited = HashSet::new();
        let ov_chunk = layout.usable_size.saturating_sub(4);
        while ov_page > 0
            && payload.len() < payload_size
            && ov_visited.len() < 64
            && ov_visited.insert(ov_page)
        {
            let Ok(ov_buf) = read_sqlite_page(file, ov_page, layout.page_size) else {
                break;
            };
            if ov_buf.len() < 4 {
                break;
            }
            let next_ov = u32::from_be_bytes([ov_buf[0], ov_buf[1], ov_buf[2], ov_buf[3]]);
            let need = payload_size - payload.len();
            let take = need.min(ov_chunk).min(ov_buf.len() - 4);
            payload.extend_from_slice(&ov_buf[4..4 + take]);
            ov_page = next_ov;
        }
    }
    Some(payload)
}

fn read_table_btree_records(
    file: &mut File,
    root_page: u32,
    page_size: usize,
    usable_size: usize,
    encoding_code: u32,
    max_records: usize,
    max_pages: usize,
) -> Result<Vec<SqliteRow>, String> {
    let mut visited: HashSet<u32> = HashSet::new();
    let mut records = Vec::new();
    let mut stack = vec![root_page];

    let min_local = ((usable_size.saturating_sub(12)) * 32 / 255).saturating_sub(23);
    let tbl_layout = SqlitePageLayout {
        page_size,
        usable_size,
        max_local: usable_size.saturating_sub(35),
        min_local,
    };
    let idx_layout = SqlitePageLayout {
        page_size,
        usable_size,
        max_local: ((usable_size.saturating_sub(12)) * 64 / 255).saturating_sub(23),
        min_local,
    };

    while let Some(page_no) = stack.pop() {
        if records.len() >= max_records || visited.len() >= max_pages {
            break;
        }
        if !visited.insert(page_no) {
            continue;
        }
        let page = read_sqlite_page(file, page_no, page_size)?;
        let hdr_off = if page_no == 1 { 100 } else { 0 };
        if page.len() < hdr_off + 8 {
            continue;
        }
        let ptype = page[hdr_off];
        let cell_count = u16::from_be_bytes([page[hdr_off + 3], page[hdr_off + 4]]) as usize;

        match ptype {
            0x0d => {
                let ptr_base = hdr_off + 8;
                for i in 0..cell_count {
                    if records.len() >= max_records {
                        break;
                    }
                    let Some(p_off) = i.checked_mul(2).and_then(|o| ptr_base.checked_add(o)) else {
                        break;
                    };
                    if p_off + 2 > page.len() {
                        break;
                    }
                    let mut pos = u16::from_be_bytes([page[p_off], page[p_off + 1]]) as usize;
                    let Some((payload_size_u64, v1)) = read_sqlite_varint(&page, pos) else {
                        continue;
                    };
                    let Some(next_pos) = pos.checked_add(v1) else {
                        continue;
                    };
                    pos = next_pos;
                    let Some((rowid_u64, v2)) = read_sqlite_varint(&page, pos) else {
                        continue;
                    };
                    let Some(next_pos) = pos.checked_add(v2) else {
                        continue;
                    };
                    pos = next_pos;

                    if let Some(payload) =
                        read_sqlite_cell_payload(file, &page, pos, payload_size_u64, &tbl_layout)
                        && let Some(rec) = parse_sqlite_record(&payload, encoding_code)
                    {
                        records.push((Some(rowid_u64 as i64), rec));
                    }
                }
            }
            0x0a => {
                // Leaf index B-tree (used by WITHOUT ROWID tables)
                let ptr_base = hdr_off + 8;
                for i in 0..cell_count {
                    if records.len() >= max_records {
                        break;
                    }
                    let Some(p_off) = i.checked_mul(2).and_then(|o| ptr_base.checked_add(o)) else {
                        break;
                    };
                    if p_off + 2 > page.len() {
                        break;
                    }
                    let mut pos = u16::from_be_bytes([page[p_off], page[p_off + 1]]) as usize;
                    let Some((payload_size_u64, v1)) = read_sqlite_varint(&page, pos) else {
                        continue;
                    };
                    let Some(next_pos) = pos.checked_add(v1) else {
                        continue;
                    };
                    pos = next_pos;

                    if let Some(payload) =
                        read_sqlite_cell_payload(file, &page, pos, payload_size_u64, &idx_layout)
                        && let Some(rec) = parse_sqlite_record(&payload, encoding_code)
                    {
                        records.push((None, rec));
                    }
                }
            }
            0x05 | 0x02 => {
                if page.len() < hdr_off + 12 {
                    continue;
                }
                let right_child = u32::from_be_bytes([
                    page[hdr_off + 8],
                    page[hdr_off + 9],
                    page[hdr_off + 10],
                    page[hdr_off + 11],
                ]);
                if right_child > 0 {
                    stack.push(right_child);
                }
                let ptr_base = hdr_off + 12;
                for i in (0..cell_count).rev() {
                    let Some(p_off) = i.checked_mul(2).and_then(|o| ptr_base.checked_add(o)) else {
                        break;
                    };
                    if p_off + 2 > page.len() {
                        break;
                    }
                    let cell_off = u16::from_be_bytes([page[p_off], page[p_off + 1]]) as usize;
                    if let Some(end4) = cell_off.checked_add(4)
                        && end4 <= page.len()
                    {
                        let left_child = u32::from_be_bytes([
                            page[cell_off],
                            page[cell_off + 1],
                            page[cell_off + 2],
                            page[cell_off + 3],
                        ]);
                        if left_child > 0 {
                            stack.push(left_child);
                        }
                    }
                }
                if ptype == 0x02 {
                    for i in 0..cell_count {
                        if records.len() >= max_records {
                            break;
                        }
                        let Some(p_off) = i.checked_mul(2).and_then(|o| ptr_base.checked_add(o))
                        else {
                            break;
                        };
                        if p_off + 2 > page.len() {
                            break;
                        }
                        let cell_off = u16::from_be_bytes([page[p_off], page[p_off + 1]]) as usize;
                        let Some(mut pos) = cell_off.checked_add(4) else {
                            continue;
                        };
                        let Some((payload_size_u64, v1)) = read_sqlite_varint(&page, pos) else {
                            continue;
                        };
                        let Some(next_pos) = pos.checked_add(v1) else {
                            continue;
                        };
                        pos = next_pos;
                        if let Some(payload) = read_sqlite_cell_payload(
                            file,
                            &page,
                            pos,
                            payload_size_u64,
                            &idx_layout,
                        ) && let Some(rec) = parse_sqlite_record(&payload, encoding_code)
                        {
                            records.push((None, rec));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    Ok(records)
}

fn read_sqlite_varint(buf: &[u8], start: usize) -> Option<(u64, usize)> {
    let mut val: u64 = 0;
    for i in 0..9 {
        let idx = start.checked_add(i)?;
        let b = *buf.get(idx)?;
        if i == 8 {
            val = (val << 8) | (b as u64);
            return Some((val, 9));
        }
        val = (val << 7) | ((b & 0x7f) as u64);
        if (b & 0x80) == 0 {
            return Some((val, i + 1));
        }
    }
    None
}

fn parse_sqlite_record(payload: &[u8], encoding_code: u32) -> Option<Vec<SqliteValue>> {
    let (hdr_len_u64, mut hdr_pos) = read_sqlite_varint(payload, 0)?;
    let hdr_len = usize::try_from(hdr_len_u64).ok()?;
    if hdr_len > payload.len() || hdr_len < hdr_pos {
        return None;
    }

    let mut serial_types = Vec::new();
    while hdr_pos < hdr_len {
        if serial_types.len() >= 2_048 {
            return None;
        }
        let (st, n) = read_sqlite_varint(payload, hdr_pos)?;
        serial_types.push(st);
        hdr_pos = hdr_pos.checked_add(n)?;
    }

    let mut val_pos = hdr_len;
    let mut out = Vec::with_capacity(serial_types.len().min(256));
    for st in serial_types {
        let val = match st {
            0 => SqliteValue::Null,
            1 => {
                let b = *payload.get(val_pos)? as i8;
                val_pos = val_pos.checked_add(1)?;
                SqliteValue::Int(b as i64)
            }
            2 => {
                let end = val_pos.checked_add(2)?;
                let s = payload.get(val_pos..end)?;
                val_pos = end;
                SqliteValue::Int(i16::from_be_bytes([s[0], s[1]]) as i64)
            }
            3 => {
                let end = val_pos.checked_add(3)?;
                let s = payload.get(val_pos..end)?;
                val_pos = end;
                let sign = if s[0] & 0x80 != 0 { 0xff } else { 0x00 };
                SqliteValue::Int(i32::from_be_bytes([sign, s[0], s[1], s[2]]) as i64)
            }
            4 => {
                let end = val_pos.checked_add(4)?;
                let s = payload.get(val_pos..end)?;
                val_pos = end;
                SqliteValue::Int(i32::from_be_bytes([s[0], s[1], s[2], s[3]]) as i64)
            }
            5 => {
                let end = val_pos.checked_add(6)?;
                let s = payload.get(val_pos..end)?;
                val_pos = end;
                let sign = if s[0] & 0x80 != 0 { 0xff } else { 0x00 };
                SqliteValue::Int(i64::from_be_bytes([
                    sign, sign, s[0], s[1], s[2], s[3], s[4], s[5],
                ]))
            }
            6 => {
                let end = val_pos.checked_add(8)?;
                let s = payload.get(val_pos..end)?;
                val_pos = end;
                SqliteValue::Int(i64::from_be_bytes([
                    s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
                ]))
            }
            7 => {
                let end = val_pos.checked_add(8)?;
                let s = payload.get(val_pos..end)?;
                val_pos = end;
                SqliteValue::Float(f64::from_be_bytes([
                    s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
                ]))
            }
            8 => SqliteValue::Int(0),
            9 => SqliteValue::Int(1),
            n if n >= 12 && n % 2 == 0 => {
                let len = usize::try_from((n - 12) / 2).ok()?;
                let end = val_pos.checked_add(len)?;
                if end > payload.len() {
                    return None;
                }
                val_pos = end;
                SqliteValue::Blob(len)
            }
            n if n >= 13 && n % 2 == 1 => {
                let len = usize::try_from((n - 13) / 2).ok()?;
                let end = val_pos.checked_add(len)?;
                let bytes = payload.get(val_pos..end)?;
                val_pos = end;
                let text = match encoding_code {
                    2 => decode_utf16_le(bytes),
                    3 => decode_utf16_be(bytes),
                    _ => String::from_utf8_lossy(bytes).into_owned(),
                };
                SqliteValue::Text(text)
            }
            _ => SqliteValue::Null,
        };
        out.push(val);
    }

    Some(out)
}

fn decode_utf16_le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_utf16_be(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

// ============================================================================
// Pure-Rust Apache Parquet Thrift Compact Protocol footer inspector
// ============================================================================

struct ThriftReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ThriftReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        let b = *self
            .data
            .get(self.pos)
            .ok_or_else(|| "Unexpected EOF in Parquet Thrift footer".to_string())?;
        self.pos += 1;
        Ok(b)
    }

    fn read_varint(&mut self) -> Result<u64, String> {
        let mut result: u64 = 0;
        let mut shift = 0u32;
        for step in 0..10 {
            let b = self.read_u8()?;
            if step == 9 && b > 1 {
                return Err("Thrift varint overflow in Parquet footer".to_string());
            }
            result |= ((b & 0x7f) as u64) << shift;
            if (b & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err("Thrift varint overflow in Parquet footer".to_string())
    }

    fn read_zigzag_i64(&mut self) -> Result<i64, String> {
        let n = self.read_varint()?;
        Ok(((n >> 1) as i64) ^ -((n & 1) as i64))
    }

    fn read_zigzag_i32(&mut self) -> Result<i32, String> {
        Ok(self.read_zigzag_i64()? as i32)
    }

    fn read_binary(&mut self) -> Result<&'a [u8], String> {
        let len = usize::try_from(self.read_varint()?)
            .map_err(|_| "Thrift binary length overflow".to_string())?;
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "Thrift binary length overflow".to_string())?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| "Thrift binary out of bounds".to_string())?;
        self.pos = end;
        Ok(slice)
    }

    fn read_string(&mut self) -> Result<String, String> {
        let bytes = self.read_binary()?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    /// Read next struct field header. Returns `Ok(None)` on STOP (0x00).
    fn read_field_header(&mut self, last_field_id: &mut i16) -> Result<Option<(i16, u8)>, String> {
        let b = self.read_u8()?;
        if b == 0 {
            return Ok(None);
        }
        let field_type = b & 0x0f;
        let delta = (b >> 4) as i16;
        let field_id = if delta == 0 {
            self.read_zigzag_i64()? as i16
        } else {
            last_field_id
                .checked_add(delta)
                .ok_or_else(|| "Thrift field id overflow".to_string())?
        };
        *last_field_id = field_id;
        Ok(Some((field_id, field_type)))
    }

    fn read_list_header(&mut self) -> Result<(usize, u8), String> {
        let b = self.read_u8()?;
        let elem_type = b & 0x0f;
        let size_nibble = (b >> 4) as usize;
        let len = if size_nibble == 15 {
            usize::try_from(self.read_varint()?)
                .map_err(|_| "Thrift list length overflow".to_string())?
        } else {
            size_nibble
        };
        let remaining = self.data.len().saturating_sub(self.pos);
        if len > remaining {
            return Err(format!(
                "Thrift list length {len} exceeds remaining footer bytes ({remaining})"
            ));
        }
        Ok((len, elem_type))
    }

    fn skip_value(&mut self, field_type: u8, depth: usize) -> Result<(), String> {
        self.skip_value_inner(field_type, depth, false)
    }

    fn skip_value_inner(
        &mut self,
        field_type: u8,
        depth: usize,
        in_container: bool,
    ) -> Result<(), String> {
        if depth > 32 {
            return Err("Parquet Thrift nesting depth exceeded".to_string());
        }
        match field_type {
            1 | 2 => {
                // In Thrift Compact Protocol, struct bool fields carry value in the field header
                // (0 extra bytes), whereas bool elements in lists/sets/maps occupy 1 byte each.
                if in_container {
                    let _ = self.read_u8()?;
                }
                Ok(())
            }
            3 => {
                let _ = self.read_u8()?;
                Ok(())
            }
            4..=6 => {
                let _ = self.read_varint()?;
                Ok(())
            }
            7 => {
                let end = self
                    .pos
                    .checked_add(8)
                    .ok_or_else(|| "Thrift double overflow".to_string())?;
                if end > self.data.len() {
                    return Err("Thrift double EOF".to_string());
                }
                self.pos = end;
                Ok(())
            }
            8 => {
                let _ = self.read_binary()?;
                Ok(())
            }
            9 | 10 => {
                let (len, elem_type) = self.read_list_header()?;
                for _ in 0..len {
                    self.skip_value_inner(elem_type, depth + 1, true)?;
                }
                Ok(())
            }
            11 => {
                let len = usize::try_from(self.read_varint()?)
                    .map_err(|_| "Thrift map length overflow".to_string())?;
                let remaining = self.data.len().saturating_sub(self.pos);
                if len > remaining {
                    return Err(format!(
                        "Thrift map length {len} exceeds remaining footer bytes ({remaining})"
                    ));
                }
                if len > 0 {
                    let kv_types = self.read_u8()?;
                    let k_type = kv_types >> 4;
                    let v_type = kv_types & 0x0f;
                    for _ in 0..len {
                        self.skip_value_inner(k_type, depth + 1, true)?;
                        self.skip_value_inner(v_type, depth + 1, true)?;
                    }
                }
                Ok(())
            }
            12 => {
                let mut last_id = 0i16;
                while let Some((_, ft)) = self.read_field_header(&mut last_id)? {
                    self.skip_value_inner(ft, depth + 1, false)?;
                }
                Ok(())
            }
            13 => {
                let end = self
                    .pos
                    .checked_add(16)
                    .ok_or_else(|| "Thrift UUID overflow".to_string())?;
                if end > self.data.len() {
                    return Err("Thrift UUID EOF".to_string());
                }
                self.pos = end;
                Ok(())
            }
            other => Err(format!("Unsupported Thrift compact type id: {other}")),
        }
    }
}

#[derive(Default)]
struct ParquetSchemaElement {
    name: String,
    physical_type: Option<i32>,
    type_length: Option<i32>,
    repetition_type: Option<i32>,
    num_children: Option<i32>,
    converted_type: Option<i32>,
    scale: Option<i32>,
    precision: Option<i32>,
    logical_type: Option<String>,
}

#[derive(Default)]
struct ParquetColumnChunkMeta {
    path: String,
    codec: i32,
    total_uncompressed_size: i64,
    total_compressed_size: i64,
    null_count: Option<i64>,
    distinct_count: Option<i64>,
}

#[derive(Default)]
struct ParquetRowGroup {
    columns: Vec<ParquetColumnChunkMeta>,
    total_byte_size: i64,
    num_rows: i64,
}

#[derive(Default)]
struct ParquetFileMeta {
    version: i32,
    schema: Vec<ParquetSchemaElement>,
    num_rows: i64,
    row_groups: Vec<ParquetRowGroup>,
    key_value_metadata: Vec<(String, String)>,
    created_by: Option<String>,
}

fn parquet_physical_type_name(t: i32) -> &'static str {
    match t {
        0 => "BOOLEAN",
        1 => "INT32",
        2 => "INT64",
        3 => "INT96",
        4 => "FLOAT",
        5 => "DOUBLE",
        6 => "BYTE_ARRAY",
        7 => "FIXED_LEN_BYTE_ARRAY",
        _ => "UNKNOWN",
    }
}

fn parquet_repetition_name(r: i32) -> &'static str {
    match r {
        0 => "REQUIRED",
        1 => "OPTIONAL",
        2 => "REPEATED",
        _ => "UNKNOWN",
    }
}

fn parquet_converted_type_name(c: i32) -> &'static str {
    match c {
        0 => "UTF8",
        1 => "MAP",
        2 => "MAP_KEY_VALUE",
        3 => "LIST",
        4 => "ENUM",
        5 => "DECIMAL",
        6 => "DATE",
        7 => "TIME_MILLIS",
        8 => "TIME_MICROS",
        9 => "TIMESTAMP_MILLIS",
        10 => "TIMESTAMP_MICROS",
        11 => "UINT_8",
        12 => "UINT_16",
        13 => "UINT_32",
        14 => "UINT_64",
        15 => "INT_8",
        16 => "INT_16",
        17 => "INT_32",
        18 => "INT_64",
        19 => "JSON",
        20 => "BSON",
        21 => "INTERVAL",
        _ => "LOGICAL",
    }
}

fn parquet_codec_name(c: i32) -> &'static str {
    match c {
        0 => "UNCOMPRESSED",
        1 => "SNAPPY",
        2 => "GZIP",
        3 => "LZO",
        4 => "BROTLI",
        5 => "LZ4",
        6 => "ZSTD",
        7 => "LZ4_RAW",
        _ => "UNKNOWN",
    }
}

fn inspect_parquet(
    file: &mut File,
    file_len: u64,
    max_bytes: usize,
    path: &Path,
) -> Result<String, String> {
    if file_len < 12 {
        return Err(format!("Parquet file {} is too small", path.display()));
    }
    file.seek(SeekFrom::Start(file_len - 8))
        .map_err(|e| format!("Parquet seek tail failed: {e}"))?;
    let mut tail = [0u8; 8];
    file.read_exact(&mut tail)
        .map_err(|e| format!("Parquet read tail failed: {e}"))?;
    if &tail[4..8] != b"PAR1" {
        return Err(format!("Missing trailing PAR1 magic in {}", path.display()));
    }

    let footer_len = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]) as u64;
    let max_footer = (max_bytes as u64).min(32 * 1024 * 1024);
    if footer_len == 0 || footer_len > max_footer || footer_len + 12 > file_len {
        return Err(format!(
            "Invalid Parquet footer length {footer_len} in {}",
            path.display()
        ));
    }

    file.seek(SeekFrom::Start(file_len - 8 - footer_len))
        .map_err(|e| format!("Parquet seek footer failed: {e}"))?;
    let mut footer_bytes = vec![0u8; footer_len as usize];
    file.read_exact(&mut footer_bytes)
        .map_err(|e| format!("Parquet read footer failed: {e}"))?;

    let mut r = ThriftReader::new(&footer_bytes);
    let meta = parse_parquet_file_meta(&mut r)?;

    let created = meta.created_by.as_deref().unwrap_or("(unknown)");
    let mut out = format!(
        "Parquet file (file_bytes={file_len}, version={}, num_rows={}, row_groups={}, created_by={created})\n",
        meta.version,
        meta.num_rows,
        meta.row_groups.len()
    );

    out.push_str(&format!("\n## Schema ({} elements)\n", meta.schema.len()));
    let mut remaining_children: Vec<i32> = Vec::new();
    for elem in &meta.schema {
        let depth = remaining_children.len().min(32);
        let indent = "  ".repeat(depth);
        let rep = elem
            .repetition_type
            .map(parquet_repetition_name)
            .unwrap_or("ROOT");
        let ty = match elem.physical_type {
            Some(pt) => {
                let base = parquet_physical_type_name(pt);
                let mut extra = Vec::new();
                if let Some(len) = elem.type_length {
                    extra.push(format!("len={len}"));
                }
                if let Some(ref lt) = elem.logical_type {
                    extra.push(lt.clone());
                } else if let Some(ct) = elem.converted_type {
                    extra.push(parquet_converted_type_name(ct).to_string());
                }
                if let (Some(p), Some(s)) = (elem.precision, elem.scale) {
                    extra.push(format!("decimal({p},{s})"));
                }
                if extra.is_empty() {
                    base.to_string()
                } else {
                    format!("{base} ({})", extra.join(", "))
                }
            }
            None => {
                let mut group_str = format!("GROUP (children={})", elem.num_children.unwrap_or(0));
                if let Some(ref lt) = elem.logical_type {
                    group_str.push_str(&format!(", {lt}"));
                } else if let Some(ct) = elem.converted_type {
                    group_str.push_str(&format!(", {}", parquet_converted_type_name(ct)));
                }
                group_str
            }
        };
        out.push_str(&format!("{indent}- {} : {ty} [{rep}]\n", elem.name));

        if let Some(last) = remaining_children.last_mut() {
            *last -= 1;
            while remaining_children.last().is_some_and(|&c| c <= 0) {
                remaining_children.pop();
            }
        }
        if let Some(children) = elem.num_children
            && children > 0
        {
            remaining_children.push(children);
        }
    }

    #[derive(Default)]
    struct ParquetColAgg {
        codec: i32,
        uncompressed: i64,
        compressed: i64,
        null_count: Option<i64>,
        distinct_count: Option<i64>,
    }

    // Aggregate per-column storage stats across row groups
    let mut col_stats: BTreeMap<String, ParquetColAgg> = BTreeMap::new();
    for rg in &meta.row_groups {
        for c in &rg.columns {
            let slot = col_stats
                .entry(c.path.clone())
                .or_insert_with(|| ParquetColAgg {
                    codec: c.codec,
                    ..Default::default()
                });
            slot.uncompressed = slot.uncompressed.saturating_add(c.total_uncompressed_size);
            slot.compressed = slot.compressed.saturating_add(c.total_compressed_size);
            if let Some(nc) = c.null_count {
                slot.null_count = Some(slot.null_count.unwrap_or(0).saturating_add(nc));
            }
            if let Some(dc) = c.distinct_count {
                slot.distinct_count = Some(slot.distinct_count.map_or(dc, |prev| prev.max(dc)));
            }
        }
    }

    if !col_stats.is_empty() {
        out.push_str(&format!(
            "\n## Column storage ({} columns)\n",
            col_stats.len()
        ));
        for (col_path, agg) in col_stats {
            let ratio = if agg.compressed > 0 {
                agg.uncompressed as f64 / agg.compressed as f64
            } else {
                1.0
            };
            let null_str = match agg.null_count {
                Some(n) => format!(", nulls={n}"),
                None => String::new(),
            };
            let distinct_str = match agg.distinct_count {
                Some(d) => format!(", distinct={d}"),
                None => String::new(),
            };
            out.push_str(&format!(
                "- {col_path}: codec={}, raw={} B -> compressed={} B ({ratio:.2}x){null_str}{distinct_str}\n",
                parquet_codec_name(agg.codec),
                agg.uncompressed,
                agg.compressed
            ));
        }
    }

    if !meta.row_groups.is_empty() {
        out.push_str(&format!("\n## Row groups ({})\n", meta.row_groups.len()));
        for (idx, rg) in meta.row_groups.iter().take(50).enumerate() {
            out.push_str(&format!(
                "- rg[{idx}]: rows={}, total_byte_size={} B, columns={}\n",
                rg.num_rows,
                rg.total_byte_size,
                rg.columns.len()
            ));
        }
    }

    if !meta.key_value_metadata.is_empty() {
        out.push_str(&format!(
            "\n## Key-value metadata ({})\n",
            meta.key_value_metadata.len()
        ));
        for (k, v) in meta.key_value_metadata.iter().take(20) {
            let clipped = if v.chars().count() > 120 {
                format!("{}...", v.chars().take(120).collect::<String>())
            } else {
                v.clone()
            };
            out.push_str(&format!("- {k}: {clipped}\n"));
        }
    }

    Ok(out)
}

const MAX_PARQUET_SCHEMA_ELEMS: usize = 8_192;
const MAX_PARQUET_ROW_GROUPS: usize = 4_096;
const MAX_PARQUET_COLUMNS: usize = 8_192;
const MAX_PARQUET_KV: usize = 4_096;

fn parse_parquet_file_meta(r: &mut ThriftReader<'_>) -> Result<ParquetFileMeta, String> {
    let mut meta = ParquetFileMeta::default();
    let mut last_id = 0i16;
    while let Some((fid, ftype)) = r.read_field_header(&mut last_id)? {
        match (fid, ftype) {
            (1, 5) => meta.version = r.read_zigzag_i32()?,
            (2, 9) => {
                let (len, _) = r.read_list_header()?;
                if len > MAX_PARQUET_SCHEMA_ELEMS {
                    return Err(format!(
                        "Parquet schema element count {len} exceeds safety limit ({MAX_PARQUET_SCHEMA_ELEMS})"
                    ));
                }
                for _ in 0..len {
                    meta.schema.push(parse_parquet_schema_element(r)?);
                }
            }
            (3, 6) => meta.num_rows = r.read_zigzag_i64()?,
            (4, 9) => {
                let (len, _) = r.read_list_header()?;
                if len > MAX_PARQUET_ROW_GROUPS {
                    return Err(format!(
                        "Parquet row group count {len} exceeds safety limit ({MAX_PARQUET_ROW_GROUPS})"
                    ));
                }
                for _ in 0..len {
                    meta.row_groups.push(parse_parquet_row_group(r)?);
                }
            }
            (5, 9) => {
                let (len, _) = r.read_list_header()?;
                if len > MAX_PARQUET_KV {
                    return Err(format!(
                        "Parquet key_value_metadata count {len} exceeds safety limit ({MAX_PARQUET_KV})"
                    ));
                }
                for _ in 0..len {
                    meta.key_value_metadata.push(parse_parquet_kv(r)?);
                }
            }
            (6, 8) => meta.created_by = Some(r.read_string()?),
            _ => r.skip_value(ftype, 0)?,
        }
    }
    Ok(meta)
}

fn parse_parquet_schema_element(r: &mut ThriftReader<'_>) -> Result<ParquetSchemaElement, String> {
    let mut elem = ParquetSchemaElement::default();
    let mut last_id = 0i16;
    while let Some((fid, ftype)) = r.read_field_header(&mut last_id)? {
        match (fid, ftype) {
            (1, 5) => elem.physical_type = Some(r.read_zigzag_i32()?),
            (2, 5) => elem.type_length = Some(r.read_zigzag_i32()?),
            (3, 5) => elem.repetition_type = Some(r.read_zigzag_i32()?),
            (4, 8) => elem.name = r.read_string()?,
            (5, 5) => elem.num_children = Some(r.read_zigzag_i32()?),
            (6, 5) => elem.converted_type = Some(r.read_zigzag_i32()?),
            (7, 5) => elem.scale = Some(r.read_zigzag_i32()?),
            (8, 5) => elem.precision = Some(r.read_zigzag_i32()?),
            (10, 12) => elem.logical_type = parse_parquet_logical_type(r)?,
            _ => r.skip_value(ftype, 0)?,
        }
    }
    Ok(elem)
}

/// Decode Parquet 2.x `LogicalType` Thrift union (field 10 of `SchemaElement`).
fn parse_parquet_logical_type(r: &mut ThriftReader<'_>) -> Result<Option<String>, String> {
    let mut label = None;
    let mut last_id = 0i16;
    while let Some((fid, ftype)) = r.read_field_header(&mut last_id)? {
        let name = match fid {
            1 => "STRING",
            2 => "MAP",
            3 => "LIST",
            4 => "ENUM",
            5 => "DECIMAL",
            6 => "DATE",
            7 => "TIME",
            8 => "TIMESTAMP",
            10 => "INT",
            11 => "UNKNOWN",
            12 => "JSON",
            13 => "BSON",
            14 => "UUID",
            15 => "FLOAT16",
            _ => "LOGICAL",
        };
        if label.is_none() {
            label = Some(name.to_string());
        }
        r.skip_value(ftype, 0)?;
    }
    Ok(label)
}

fn parse_parquet_row_group(r: &mut ThriftReader<'_>) -> Result<ParquetRowGroup, String> {
    let mut rg = ParquetRowGroup::default();
    let mut last_id = 0i16;
    while let Some((fid, ftype)) = r.read_field_header(&mut last_id)? {
        match (fid, ftype) {
            (1, 9) => {
                let (len, _) = r.read_list_header()?;
                if len > MAX_PARQUET_COLUMNS {
                    return Err(format!(
                        "Parquet column count {len} exceeds safety limit ({MAX_PARQUET_COLUMNS})"
                    ));
                }
                for _ in 0..len {
                    rg.columns.push(parse_parquet_column_chunk(r)?);
                }
            }
            (2, 6) => rg.total_byte_size = r.read_zigzag_i64()?,
            (3, 6) => rg.num_rows = r.read_zigzag_i64()?,
            _ => r.skip_value(ftype, 0)?,
        }
    }
    Ok(rg)
}

fn parse_parquet_column_chunk(r: &mut ThriftReader<'_>) -> Result<ParquetColumnChunkMeta, String> {
    let mut col = ParquetColumnChunkMeta::default();
    let mut last_id = 0i16;
    while let Some((fid, ftype)) = r.read_field_header(&mut last_id)? {
        match (fid, ftype) {
            (3, 12) => col = parse_parquet_column_meta(r)?,
            _ => r.skip_value(ftype, 0)?,
        }
    }
    Ok(col)
}

fn parse_parquet_column_meta(r: &mut ThriftReader<'_>) -> Result<ParquetColumnChunkMeta, String> {
    let mut col = ParquetColumnChunkMeta::default();
    let mut last_id = 0i16;
    while let Some((fid, ftype)) = r.read_field_header(&mut last_id)? {
        match (fid, ftype) {
            (3, 9) => {
                let (len, _) = r.read_list_header()?;
                let mut parts = Vec::with_capacity(len.min(1024));
                for _ in 0..len {
                    parts.push(r.read_string()?);
                }
                col.path = parts.join(".");
            }
            (4, 5) => col.codec = r.read_zigzag_i32()?,
            (6, 6) => col.total_uncompressed_size = r.read_zigzag_i64()?,
            (7, 6) => col.total_compressed_size = r.read_zigzag_i64()?,
            (12, 12) => {
                let (nulls, distinct) = parse_parquet_statistics(r)?;
                col.null_count = nulls;
                col.distinct_count = distinct;
            }
            _ => r.skip_value(ftype, 0)?,
        }
    }
    Ok(col)
}

fn parse_parquet_statistics(
    r: &mut ThriftReader<'_>,
) -> Result<(Option<i64>, Option<i64>), String> {
    let mut null_count = None;
    let mut distinct_count = None;
    let mut last_id = 0i16;
    while let Some((fid, ftype)) = r.read_field_header(&mut last_id)? {
        match (fid, ftype) {
            (3, 6) => null_count = Some(r.read_zigzag_i64()?),
            (4, 6) => distinct_count = Some(r.read_zigzag_i64()?),
            _ => r.skip_value(ftype, 0)?,
        }
    }
    Ok((null_count, distinct_count))
}

fn parse_parquet_kv(r: &mut ThriftReader<'_>) -> Result<(String, String), String> {
    let mut key = String::new();
    let mut val = String::new();
    let mut last_id = 0i16;
    while let Some((fid, ftype)) = r.read_field_header(&mut last_id)? {
        match (fid, ftype) {
            (1, 8) => key = r.read_string()?,
            (2, 8) => val = r.read_string()?,
            _ => r.skip_value(ftype, 0)?,
        }
    }
    Ok((key, val))
}

// ============================================================================
// Pure-Rust PDF metadata & text inspector (FlateDecode, ObjStm, ToUnicode CMap)
// ============================================================================

#[derive(Clone)]
struct PdfObject {
    dict: String,
    stream: Option<Vec<u8>>,
}

fn inspect_pdf(
    file: &mut File,
    file_len: u64,
    max_bytes: usize,
    path: &Path,
) -> Result<String, String> {
    if file_len > max_bytes as u64 {
        return Err(format!(
            "PDF file {} ({file_len} bytes) exceeds max ingest limit of {max_bytes} bytes (override with --max-ingest-mb)",
            path.display()
        ));
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("PDF seek failed: {e}"))?;
    let mut raw = Vec::with_capacity(file_len as usize);
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut raw)
        .map_err(|e| format!("PDF read failed: {e}"))?;
    if raw.len() > max_bytes {
        return Err(format!(
            "PDF file {} exceeds max ingest limit of {max_bytes} bytes",
            path.display()
        ));
    }

    let version = extract_pdf_version(&raw);
    let mut objects = parse_pdf_objects(&raw, max_bytes);

    // Expand PDF 1.5+ compressed Object Streams (/Type /ObjStm) so metadata/page dicts are visible.
    let objstm_ids: Vec<u32> = objects
        .iter()
        .filter(|(_, o)| o.dict.contains("/ObjStm") && o.stream.is_some())
        .map(|(&id, _)| id)
        .collect();
    for id in objstm_ids {
        if let Some(obj) = objects.get(&id).cloned()
            && let Some(ref stream_bytes) = obj.stream
        {
            for (sub_id, sub_dict) in expand_pdf_objstm(&obj.dict, stream_bytes) {
                objects.entry(sub_id).or_insert(PdfObject {
                    dict: sub_dict,
                    stream: None,
                });
            }
        }
    }

    // Collect global ToUnicode CMap mappings across font CMap streams.
    let mut cmap: HashMap<u32, String> = HashMap::new();
    for obj in objects.values() {
        if let Some(ref data) = obj.stream
            && (find_bytes(data, b"beginbfchar").is_some()
                || find_bytes(data, b"beginbfrange").is_some())
        {
            parse_tounicode_cmap(data, &mut cmap);
        }
    }

    // Extract /Info metadata from objects with standard info keys.
    let mut title = None;
    let mut author = None;
    let mut subject = None;
    let mut creator = None;
    let mut producer = None;
    for obj in objects.values() {
        if obj.stream.is_none() {
            if title.is_none() {
                title = extract_pdf_dict_string(&obj.dict, "/Title");
            }
            if author.is_none() {
                author = extract_pdf_dict_string(&obj.dict, "/Author");
            }
            if subject.is_none() {
                subject = extract_pdf_dict_string(&obj.dict, "/Subject");
            }
            if creator.is_none() {
                creator = extract_pdf_dict_string(&obj.dict, "/Creator");
            }
            if producer.is_none() {
                producer = extract_pdf_dict_string(&obj.dict, "/Producer");
            }
        }
    }

    // Order page objects by traversing the /Pages /Kids tree first, then append any
    // remaining /Type /Page objects in ascending object-ID order.
    let ordered_page_ids = collect_ordered_pdf_page_ids(&objects);
    let mut page_entries: Vec<(u32, Vec<u32>)> = Vec::with_capacity(ordered_page_ids.len());
    for id in ordered_page_ids {
        if let Some(obj) = objects.get(&id) {
            let content_refs = extract_pdf_contents_refs(&obj.dict);
            page_entries.push((id, content_refs));
        }
    }

    let mut page_texts: Vec<String> = Vec::new();
    let mut used_streams: HashSet<u32> = HashSet::new();
    for (_, refs) in &page_entries {
        let mut combined = String::new();
        for &cid in refs {
            used_streams.insert(cid);
            if let Some(obj) = objects.get(&cid)
                && let Some(ref data) = obj.stream
            {
                let t = extract_pdf_stream_text(data, &cmap);
                if !t.is_empty() {
                    if !combined.is_empty() {
                        combined.push('\n');
                    }
                    combined.push_str(&t);
                }
            }
        }
        page_texts.push(combined);
    }

    // Fallback if pages didn't reference content streams directly (e.g., inline or non-standard structure).
    if page_texts.is_empty() || page_texts.iter().all(|t| t.trim().is_empty()) {
        let mut sorted_ids: Vec<u32> = objects.keys().copied().collect();
        sorted_ids.sort();
        for id in sorted_ids {
            if used_streams.contains(&id) {
                continue;
            }
            if let Some(obj) = objects.get(&id)
                && let Some(ref data) = obj.stream
                && find_bytes(data, b"BT").is_some()
            {
                let t = extract_pdf_stream_text(data, &cmap);
                if !t.trim().is_empty() {
                    page_texts.push(t);
                }
            }
        }
    }

    let encrypted = find_bytes(&raw, b"/Encrypt").is_some();
    let page_count = page_entries.len().max(page_texts.len());
    let mut out =
        format!("PDF document (version={version}, file_bytes={file_len}, pages={page_count})\n");
    if encrypted {
        out.push_str(
            "Encrypted: yes (encrypted PDF streams cannot be extracted without decryption)\n",
        );
    }
    if let Some(t) = title {
        out.push_str(&format!("Title: {t}\n"));
    }
    if let Some(a) = author {
        out.push_str(&format!("Author: {a}\n"));
    }
    if let Some(s) = subject {
        out.push_str(&format!("Subject: {s}\n"));
    }
    if let Some(c) = creator {
        out.push_str(&format!("Creator: {c}\n"));
    }
    if let Some(p) = producer {
        out.push_str(&format!("Producer: {p}\n"));
    }

    if page_texts.is_empty() || page_texts.iter().all(|t| t.trim().is_empty()) {
        if encrypted {
            out.push_str("\n(PDF is encrypted; text streams cannot be extracted.)\n");
        } else {
            out.push_str("\n(No extractable text streams found; PDF may contain scanned images or unsupported encodings.)\n");
        }
    } else {
        for (idx, text) in page_texts.iter().enumerate() {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            out.push_str(&format!("\n--- Page {} ---\n{trimmed}\n", idx + 1));
        }
    }

    Ok(out)
}

fn collect_ordered_pdf_page_ids(objects: &HashMap<u32, PdfObject>) -> Vec<u32> {
    let mut ordered = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();

    // Find root /Pages object (either referenced from /Catalog or a /Type /Pages without /Parent).
    let mut root_pages: Vec<u32> = Vec::new();
    for obj in objects.values() {
        if obj.dict.contains("/Catalog")
            && let Some(idx) = obj.dict.find("/Pages")
        {
            let rest = &obj.dict[idx + 6..];
            if let Some(&pages_id) = parse_pdf_ref_list(rest).first()
                && !root_pages.contains(&pages_id)
            {
                root_pages.push(pages_id);
            }
        }
    }
    if root_pages.is_empty() {
        let mut candidates: Vec<u32> = objects
            .iter()
            .filter(|(_, o)| is_pdf_pages_tree_dict(&o.dict) && !o.dict.contains("/Parent"))
            .map(|(&id, _)| id)
            .collect();
        candidates.sort();
        root_pages = candidates;
    }

    let mut visited_nodes: HashSet<u32> = HashSet::new();
    for root in root_pages {
        walk_pdf_pages_tree(
            root,
            objects,
            &mut visited_nodes,
            &mut seen,
            &mut ordered,
            0,
        );
    }

    // Append any /Type /Page objects not reached via /Pages tree (e.g. broken xref or ObjStm edge cases).
    let mut extras: Vec<u32> = objects
        .iter()
        .filter(|(id, o)| !seen.contains(id) && is_pdf_page_dict(&o.dict))
        .map(|(&id, _)| id)
        .collect();
    extras.sort();
    ordered.extend(extras);
    ordered
}

fn walk_pdf_pages_tree(
    node_id: u32,
    objects: &HashMap<u32, PdfObject>,
    visited: &mut HashSet<u32>,
    seen_pages: &mut HashSet<u32>,
    ordered: &mut Vec<u32>,
    depth: usize,
) {
    if depth > 32 || !visited.insert(node_id) {
        return;
    }
    let Some(obj) = objects.get(&node_id) else {
        return;
    };
    if is_pdf_page_dict(&obj.dict) {
        if seen_pages.insert(node_id) {
            ordered.push(node_id);
        }
        return;
    }
    if let Some(idx) = obj.dict.find("/Kids") {
        let rest = obj.dict[idx + 5..].trim_start();
        if let Some(after) = rest.strip_prefix('[') {
            let end = after.find(']').unwrap_or(after.len());
            for kid in parse_pdf_ref_list(&after[..end]) {
                walk_pdf_pages_tree(kid, objects, visited, seen_pages, ordered, depth + 1);
            }
        }
    }
}

fn is_pdf_pages_tree_dict(dict: &str) -> bool {
    let Some(idx) = dict.find("/Type") else {
        return false;
    };
    let rest = dict[idx + 5..].trim_start();
    if let Some(after) = rest.strip_prefix("/Pages") {
        after
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric())
    } else {
        false
    }
}

fn extract_pdf_version(raw: &[u8]) -> String {
    let head_len = raw.len().min(64);
    let head = String::from_utf8_lossy(&raw[..head_len]);
    if let Some(idx) = head.find("%PDF-") {
        let rest = &head[idx + 5..];
        let ver: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        if !ver.is_empty() {
            return ver;
        }
    }
    "unknown".to_string()
}

fn find_pdf_stream_keyword(slice: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i + 6 <= slice.len() {
        let rel = find_bytes(&slice[i..], b"stream")?;
        let pos = i + rel;
        let prev_ok = pos == 0
            || slice[pos - 1].is_ascii_whitespace()
            || slice[pos - 1] == b'>'
            || slice[pos - 1] == b']';
        let after = pos + 6;
        let next_ok = matches!(slice.get(after), Some(b'\n' | b'\r'));
        if prev_ok && next_ok {
            return Some(pos);
        }
        i = pos + 6;
    }
    None
}

const MAX_PDF_OBJECTS: usize = 32_768;
const MAX_PDF_FILTERS: usize = 8;
const MAX_PDF_OBJSTM_PAIRS: usize = 16_384;
const MAX_PDF_CMAP_ENTRIES: usize = 65_536;

fn parse_pdf_objects(raw: &[u8], max_decompressed_total: usize) -> HashMap<u32, PdfObject> {
    let mut out = HashMap::new();
    let mut pos = 0usize;
    let mut decompressed_budget = max_decompressed_total;

    while pos < raw.len() && out.len() < MAX_PDF_OBJECTS {
        let Some((obj_id, body_start)) = find_next_pdf_obj(raw, pos) else {
            break;
        };
        let tail = &raw[body_start..];
        let Some(first_endobj) = find_bytes(tail, b"endobj") else {
            break;
        };

        // Check whether a real `stream` keyword begins before `endobj` (so binary stream bytes
        // containing "endobj" cannot prematurely truncate the object).
        let stream_before_endobj = find_pdf_stream_keyword(&tail[..first_endobj]);
        let (dict_bytes, stream_bytes, advance_to) = if let Some(st_pos) = stream_before_endobj {
            let dict_part = &tail[..st_pos];
            let mut s_start = st_pos + 6;
            if tail.get(s_start) == Some(&b'\r') && tail.get(s_start + 1) == Some(&b'\n') {
                s_start += 2;
            } else if tail.get(s_start) == Some(&b'\n') || tail.get(s_start) == Some(&b'\r') {
                s_start += 1;
            }
            s_start = s_start.min(tail.len());
            let s_end = find_bytes(&tail[s_start..], b"endstream")
                .map(|r| s_start + r)
                .unwrap_or_else(|| first_endobj.max(s_start));
            let after_endstream = s_end.saturating_add(9).min(tail.len());
            let endobj_abs = find_bytes(&tail[after_endstream..], b"endobj")
                .map(|r| body_start + after_endstream + r + 6)
                .unwrap_or(body_start + first_endobj.max(s_start) + 6)
                .min(raw.len());

            let mut raw_stream = &tail[s_start..s_end];
            while raw_stream.ends_with(b"\n") || raw_stream.ends_with(b"\r") {
                raw_stream = &raw_stream[..raw_stream.len() - 1];
            }
            let dict_str = String::from_utf8_lossy(dict_part).into_owned();
            let decoded =
                decode_pdf_stream_filters(&dict_str, raw_stream, &mut decompressed_budget);
            (dict_str, decoded, endobj_abs)
        } else {
            let dict_str = String::from_utf8_lossy(&tail[..first_endobj]).into_owned();
            (
                dict_str,
                None,
                (body_start + first_endobj + 6).min(raw.len()),
            )
        };

        if advance_to <= pos {
            break;
        }
        pos = advance_to;
        out.insert(
            obj_id,
            PdfObject {
                dict: dict_bytes,
                stream: stream_bytes,
            },
        );
    }
    out
}

fn extract_pdf_filters(dict: &str) -> Vec<&str> {
    let Some(idx) = dict.find("/Filter") else {
        return Vec::new();
    };
    let rest = dict[idx + 7..].trim_start();
    let slice = if let Some(after_bracket) = rest.strip_prefix('[') {
        let end = after_bracket.find(']').unwrap_or(after_bracket.len());
        &after_bracket[..end]
    } else {
        let end = rest
            .find(|c: char| {
                c.is_ascii_whitespace() || c == '>' || c == '/' && !rest.starts_with('/')
            })
            .unwrap_or(rest.len());
        // Single `/Filter /Name`
        if let Some(after_slash) = rest.strip_prefix('/') {
            let name_len = after_slash
                .find(|c: char| !c.is_ascii_alphanumeric())
                .unwrap_or(after_slash.len());
            return vec![&after_slash[..name_len]];
        }
        &rest[..end]
    };

    let mut filters = Vec::new();
    let bytes = slice.as_bytes();
    let mut i = 0;
    while i < bytes.len() && filters.len() < MAX_PDF_FILTERS {
        if bytes[i] == b'/' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
                end += 1;
            }
            if end > start {
                filters.push(&slice[start..end]);
            }
            i = end;
        } else {
            i += 1;
        }
    }
    filters
}

fn decode_pdf_stream_filters(
    dict: &str,
    raw_stream: &[u8],
    decompressed_budget: &mut usize,
) -> Option<Vec<u8>> {
    let filters = extract_pdf_filters(dict);
    if filters.is_empty() {
        if raw_stream.len() > *decompressed_budget {
            return None;
        }
        *decompressed_budget = decompressed_budget.saturating_sub(raw_stream.len());
        return Some(raw_stream.to_vec());
    }
    if *decompressed_budget == 0 || raw_stream.len() > (*decompressed_budget).saturating_mul(2) {
        return None;
    }

    let mut cur = raw_stream.to_vec();
    for filter in filters {
        match filter {
            "FlateDecode" | "Fl" => {
                if *decompressed_budget == 0 {
                    return None;
                }
                let mut dec = ZlibDecoder::new(cur.as_slice()).take(*decompressed_budget as u64);
                let mut buf = Vec::new();
                if dec.read_to_end(&mut buf).is_err() || buf.is_empty() {
                    return None;
                }
                *decompressed_budget = decompressed_budget.saturating_sub(buf.len());
                cur = buf;
            }
            "ASCIIHexDecode" | "AHx" => {
                cur = decode_pdf_ascii_hex(&cur, *decompressed_budget)?;
                *decompressed_budget = decompressed_budget.saturating_sub(cur.len());
            }
            "ASCII85Decode" | "A85" => {
                cur = decode_pdf_ascii85(&cur, *decompressed_budget)?;
                *decompressed_budget = decompressed_budget.saturating_sub(cur.len());
            }
            _ => {
                // Skip non-text binary filters (/DCTDecode JPEG, /JPXDecode, /CCITTFaxDecode, etc.).
                return None;
            }
        }
    }
    Some(cur)
}

fn decode_pdf_ascii_hex(data: &[u8], budget: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut hi: Option<u8> = None;
    for &b in data {
        if b == b'>' {
            break;
        }
        if b.is_ascii_whitespace() {
            continue;
        }
        if !b.is_ascii_hexdigit() {
            return None;
        }
        let nib = hex_nibble(b);
        if let Some(h) = hi.take() {
            if out.len() >= budget {
                return None;
            }
            out.push((h << 4) | nib);
        } else {
            hi = Some(nib);
        }
    }
    if let Some(h) = hi {
        if out.len() >= budget {
            return None;
        }
        out.push(h << 4);
    }
    Some(out)
}

fn decode_pdf_ascii85(data: &[u8], budget: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut group = [0u32; 5];
    let mut count = 0usize;
    let mut i = 0usize;

    while i < data.len() {
        let b = data[i];
        i += 1;
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'~' {
            break;
        }
        if b == b'z' && count == 0 {
            if out.len().saturating_add(4) > budget {
                return None;
            }
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        if !(b'!'..=b'u').contains(&b) {
            return None;
        }
        group[count] = (b - b'!') as u32;
        count += 1;
        if count == 5 {
            let mut val: u64 = 0;
            for g in group {
                val = val * 85 + g as u64;
            }
            if val > u32::MAX as u64 || out.len().saturating_add(4) > budget {
                return None;
            }
            out.extend_from_slice(&(val as u32).to_be_bytes());
            count = 0;
        }
    }

    if count >= 2 {
        let mut val: u64 = 0;
        for slot in group.iter().take(count) {
            val = val * 85 + *slot as u64;
        }
        for _ in count..5 {
            val = val * 85 + 84;
        }
        if val > u32::MAX as u64 {
            return None;
        }
        let bytes = (val as u32).to_be_bytes();
        let emit = count - 1;
        if out.len().saturating_add(emit) > budget {
            return None;
        }
        out.extend_from_slice(&bytes[..emit]);
    }

    Some(out)
}

fn find_next_pdf_obj(raw: &[u8], start: usize) -> Option<(u32, usize)> {
    let mut i = start;
    while i + 4 < raw.len() {
        let rel = find_bytes(&raw[i..], b" obj")?;
        let obj_pos = i + rel;
        let after = obj_pos + 4;
        let valid_after = raw
            .get(after)
            .is_none_or(|b| b.is_ascii_whitespace() || *b == b'<' || *b == b'[');
        if valid_after {
            let line_start = raw[..obj_pos]
                .iter()
                .rposition(|&b| b == b'\n' || b == b'\r')
                .map(|p| p + 1)
                .unwrap_or(0);
            let header = String::from_utf8_lossy(&raw[line_start..obj_pos]);
            let mut parts = header.split_whitespace();
            if let (Some(id_str), Some(gen_str), None) = (parts.next(), parts.next(), parts.next())
                && let (Ok(id), Ok(_gen)) = (id_str.parse::<u32>(), gen_str.parse::<u32>())
            {
                return Some((id, after));
            }
        }
        i = after;
    }
    None
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn expand_pdf_objstm(dict: &str, stream: &[u8]) -> Vec<(u32, String)> {
    let Some(n) = extract_pdf_dict_int(dict, "/N").and_then(|v| usize::try_from(v).ok()) else {
        return Vec::new();
    };
    let Some(first) = extract_pdf_dict_int(dict, "/First").and_then(|v| usize::try_from(v).ok())
    else {
        return Vec::new();
    };
    if n == 0 || first == 0 || first > stream.len() {
        return Vec::new();
    }
    let header_str = String::from_utf8_lossy(&stream[..first]);
    let nums: Vec<usize> = header_str
        .split_whitespace()
        .take(MAX_PDF_OBJSTM_PAIRS.saturating_mul(2))
        .filter_map(|t| t.parse::<usize>().ok())
        .collect();
    let pairs = (nums.len() / 2).min(n).min(MAX_PDF_OBJSTM_PAIRS);
    let mut out = Vec::with_capacity(pairs);
    for i in 0..pairs {
        let Ok(obj_id) = u32::try_from(nums[i * 2]) else {
            continue;
        };
        let Some(off) = first.checked_add(nums[i * 2 + 1]) else {
            continue;
        };
        let next_off = if i + 1 < pairs {
            match first.checked_add(nums[(i + 1) * 2 + 1]) {
                Some(v) => v,
                None => continue,
            }
        } else {
            stream.len()
        };
        if off < next_off && next_off <= stream.len() {
            let text = String::from_utf8_lossy(&stream[off..next_off]).into_owned();
            out.push((obj_id, text));
        }
    }
    out
}

fn extract_pdf_dict_int(dict: &str, key: &str) -> Option<i64> {
    let idx = dict.find(key)?;
    let rest = dict[idx + key.len()..].trim_start();
    let num: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    num.parse().ok()
}

fn is_pdf_page_dict(dict: &str) -> bool {
    let Some(idx) = dict.find("/Type") else {
        return false;
    };
    let rest = dict[idx + 5..].trim_start();
    if let Some(after) = rest.strip_prefix("/Page") {
        // Distinguish `/Type /Page` from `/Type /Pages`
        after
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric())
    } else {
        false
    }
}

fn extract_pdf_contents_refs(dict: &str) -> Vec<u32> {
    let Some(idx) = dict.find("/Contents") else {
        return Vec::new();
    };
    let rest = dict[idx + 9..].trim_start();
    if let Some(after_bracket) = rest.strip_prefix('[') {
        let end = after_bracket.find(']').unwrap_or(after_bracket.len());
        parse_pdf_ref_list(&after_bracket[..end])
    } else {
        parse_pdf_ref_list(rest).into_iter().take(1).collect()
    }
}

fn parse_pdf_ref_list(s: &str) -> Vec<u32> {
    let tokens: Vec<&str> = s.split_whitespace().collect();
    let mut refs = Vec::new();
    let mut i = 0;
    while i + 2 < tokens.len() {
        if tokens[i + 2].starts_with('R')
            && let (Ok(id), Ok(_gen)) = (tokens[i].parse::<u32>(), tokens[i + 1].parse::<u32>())
        {
            refs.push(id);
            i += 3;
            continue;
        }
        i += 1;
    }
    refs
}

fn extract_pdf_dict_string(dict: &str, key: &str) -> Option<String> {
    let idx = dict.find(key)?;
    let rest = dict[idx + key.len()..].trim_start();
    if rest.starts_with('(') {
        let (bytes, _) = parse_pdf_literal_string(rest.as_bytes(), 0)?;
        let decoded = decode_pdf_bytes_text(&bytes, None);
        if decoded.trim().is_empty() {
            None
        } else {
            Some(decoded)
        }
    } else if rest.starts_with('<') && !rest.starts_with("<<") {
        let (bytes, _) = parse_pdf_hex_string(rest.as_bytes(), 0)?;
        let decoded = decode_pdf_bytes_text(&bytes, None);
        if decoded.trim().is_empty() {
            None
        } else {
            Some(decoded)
        }
    } else {
        None
    }
}

fn parse_tounicode_cmap(data: &[u8], cmap: &mut HashMap<u32, String>) {
    let text = String::from_utf8_lossy(data);
    let mut mode = 0u8; // 1 = bfchar, 2 = bfrange
    for line in text.lines() {
        if cmap.len() >= MAX_PDF_CMAP_ENTRIES {
            break;
        }
        let trimmed = line.trim();
        if trimmed.ends_with("beginbfchar") {
            mode = 1;
            continue;
        } else if trimmed.ends_with("endbfchar") || trimmed.ends_with("endbfrange") {
            mode = 0;
            continue;
        } else if trimmed.ends_with("beginbfrange") {
            mode = 2;
            continue;
        }

        if mode == 1 {
            let hexes = extract_hex_tokens(trimmed);
            if hexes.len() >= 2
                && let Some(src) = hex_to_u32(&hexes[0])
            {
                let dst = hex_to_utf16_string(&hexes[1]);
                if !dst.is_empty() {
                    cmap.insert(src, dst);
                }
            }
        } else if mode == 2 {
            let hexes = extract_hex_tokens(trimmed);
            if let (Some(start), Some(end)) = (
                hexes.first().and_then(|h| hex_to_u32(h)),
                hexes.get(1).and_then(|h| hex_to_u32(h)),
            ) && end >= start
                && end - start <= 256
            {
                if trimmed.contains('[') && hexes.len() >= 3 {
                    // Array form: <start> <end> [<u1> <u2> ...]
                    for (offset, dst_hex) in hexes[2..].iter().enumerate() {
                        if cmap.len() >= MAX_PDF_CMAP_ENTRIES {
                            break;
                        }
                        let Some(off_u32) = u32::try_from(offset).ok() else {
                            break;
                        };
                        let Some(code) = start.checked_add(off_u32) else {
                            break;
                        };
                        if code > end {
                            break;
                        }
                        let dst = hex_to_utf16_string(dst_hex);
                        if !dst.is_empty() {
                            cmap.insert(code, dst);
                        }
                    }
                } else if let Some(dst_start) = hexes.get(2).and_then(|h| hex_to_u32(h)) {
                    for offset in 0..=(end - start) {
                        if cmap.len() >= MAX_PDF_CMAP_ENTRIES {
                            break;
                        }
                        if let (Some(src_code), Some(dst_code)) =
                            (start.checked_add(offset), dst_start.checked_add(offset))
                            && let Some(ch) = char::from_u32(dst_code)
                        {
                            cmap.insert(src_code, ch.to_string());
                        }
                    }
                }
            }
        }
    }
}

fn extract_hex_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == b'>')
        {
            let inner: String = line[i + 1..i + 1 + rel_end]
                .chars()
                .filter(|c| c.is_ascii_hexdigit())
                .collect();
            out.push(inner);
            i = i + 2 + rel_end;
            continue;
        }
        i += 1;
    }
    out
}

fn hex_to_u32(hex: &str) -> Option<u32> {
    u32::from_str_radix(hex, 16).ok()
}

fn hex_to_utf16_string(hex: &str) -> String {
    let bytes = hex_str_to_bytes(hex);
    if bytes.len() >= 2 && bytes.len() % 2 == 0 {
        decode_utf16_be(&bytes)
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

fn hex_str_to_bytes(hex: &str) -> Vec<u8> {
    let clean: Vec<u8> = hex.bytes().filter(|b| b.is_ascii_hexdigit()).collect();
    let mut out = Vec::with_capacity(clean.len().div_ceil(2));
    let mut i = 0;
    while i < clean.len() {
        let hi = hex_nibble(clean[i]);
        let lo = if i + 1 < clean.len() {
            hex_nibble(clean[i + 1])
        } else {
            0
        };
        out.push((hi << 4) | lo);
        i += 2;
    }
    out
}

fn hex_nibble(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0,
    }
}

fn parse_pdf_literal_string(data: &[u8], start: usize) -> Option<(Vec<u8>, usize)> {
    if data.get(start) != Some(&b'(') {
        return None;
    }
    let mut out = Vec::new();
    let mut depth = 1usize;
    let mut i = start + 1;
    while i < data.len() && depth > 0 {
        let b = data[i];
        if b == b'\\' && i + 1 < data.len() {
            let next = data[i + 1];
            match next {
                b'n' => {
                    out.push(b'\n');
                    i += 2;
                }
                b'r' => {
                    out.push(b'\r');
                    i += 2;
                }
                b't' => {
                    out.push(b'\t');
                    i += 2;
                }
                b'b' => {
                    out.push(0x08);
                    i += 2;
                }
                b'f' => {
                    out.push(0x0c);
                    i += 2;
                }
                b'(' | b')' | b'\\' => {
                    out.push(next);
                    i += 2;
                }
                b'\r' => {
                    i += if data.get(i + 2) == Some(&b'\n') {
                        3
                    } else {
                        2
                    };
                }
                b'\n' => {
                    i += 2;
                }
                b'0'..=b'7' => {
                    let mut val = (next - b'0') as u16;
                    let mut len = 1;
                    while len < 3 {
                        if let Some(&d) = data.get(i + 1 + len)
                            && (b'0'..=b'7').contains(&d)
                        {
                            val = (val << 3) | ((d - b'0') as u16);
                            len += 1;
                        } else {
                            break;
                        }
                    }
                    out.push((val & 0xff) as u8);
                    i += 1 + len;
                }
                other => {
                    out.push(other);
                    i += 2;
                }
            }
        } else if b == b'(' {
            depth += 1;
            out.push(b);
            i += 1;
        } else if b == b')' {
            depth -= 1;
            if depth > 0 {
                out.push(b);
            }
            i += 1;
        } else {
            out.push(b);
            i += 1;
        }
    }
    Some((out, i))
}

fn parse_pdf_hex_string(data: &[u8], start: usize) -> Option<(Vec<u8>, usize)> {
    if data.get(start) != Some(&b'<') || data.get(start + 1) == Some(&b'<') {
        return None;
    }
    let rel_end = data[start + 1..].iter().position(|&b| b == b'>')?;
    let hex_str = String::from_utf8_lossy(&data[start + 1..start + 1 + rel_end]);
    Some((hex_str_to_bytes(&hex_str), start + 2 + rel_end))
}

fn decode_pdf_bytes_text(bytes: &[u8], cmap: Option<&HashMap<u32, String>>) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xfe && bytes[1] == 0xff {
        return decode_utf16_be(&bytes[2..]);
    }
    if let Some(map) = cmap
        && !map.is_empty()
    {
        // Try 2-byte glyph codes first if even length and at least one maps cleanly.
        if bytes.len() >= 2 && bytes.len() % 2 == 0 {
            let mut hits = 0usize;
            let mut decoded = String::new();
            for chunk in bytes.chunks_exact(2) {
                let code = u16::from_be_bytes([chunk[0], chunk[1]]) as u32;
                if let Some(s) = map.get(&code) {
                    decoded.push_str(s);
                    hits += 1;
                }
            }
            if hits > 0 && hits * 2 >= bytes.len() / 2 {
                return decoded;
            }
        }
        // Try 1-byte glyph codes.
        let mut hits = 0usize;
        let mut decoded = String::new();
        for &b in bytes {
            if let Some(s) = map.get(&(b as u32)) {
                decoded.push_str(s);
                hits += 1;
            } else if (0x20..=0x7e).contains(&b) {
                decoded.push(b as char);
            }
        }
        if hits > 0 {
            return decoded;
        }
    }

    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    // Latin-1 / WinAnsi fallback
    bytes
        .iter()
        .map(|&b| {
            if b == b'\n' || b == b'\r' || b == b'\t' || (0x20..=0x7e).contains(&b) || b >= 0xa0 {
                b as char
            } else {
                ' '
            }
        })
        .collect()
}

fn extract_pdf_stream_text(data: &[u8], cmap: &HashMap<u32, String>) -> String {
    let mut out = String::new();
    let mut i = 0usize;
    let mut in_text = false;
    let mut pending_str: Option<Vec<u8>> = None;
    let mut pending_arr: Vec<String> = Vec::new();
    let cmap_opt = if cmap.is_empty() { None } else { Some(cmap) };

    while i < data.len() {
        let b = data[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'%' {
            while i < data.len() && data[i] != b'\n' && data[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if b == b'(' {
            if let Some((bytes, next)) = parse_pdf_literal_string(data, i) {
                pending_str = Some(bytes);
                i = next;
                continue;
            }
        } else if b == b'<' && data.get(i + 1) != Some(&b'<') {
            if let Some((bytes, next)) = parse_pdf_hex_string(data, i) {
                pending_str = Some(bytes);
                i = next;
                continue;
            }
        } else if b == b'[' {
            pending_arr.clear();
            i += 1;
            let mut num_buf = String::new();
            while i < data.len() && data[i] != b']' {
                let c = data[i];
                if c == b'(' {
                    if !num_buf.is_empty() {
                        if let Ok(kern) = num_buf.parse::<f64>()
                            && kern < -180.0
                        {
                            pending_arr.push(" ".to_string());
                        }
                        num_buf.clear();
                    }
                    if let Some((bytes, next)) = parse_pdf_literal_string(data, i) {
                        pending_arr.push(decode_pdf_bytes_text(&bytes, cmap_opt));
                        i = next;
                        continue;
                    }
                } else if c == b'<' && data.get(i + 1) != Some(&b'<') {
                    if !num_buf.is_empty() {
                        if let Ok(kern) = num_buf.parse::<f64>()
                            && kern < -180.0
                        {
                            pending_arr.push(" ".to_string());
                        }
                        num_buf.clear();
                    }
                    if let Some((bytes, next)) = parse_pdf_hex_string(data, i) {
                        pending_arr.push(decode_pdf_bytes_text(&bytes, cmap_opt));
                        i = next;
                        continue;
                    }
                } else if c.is_ascii_digit() || c == b'-' || c == b'.' {
                    num_buf.push(c as char);
                    i += 1;
                    continue;
                } else {
                    if !num_buf.is_empty() {
                        if let Ok(kern) = num_buf.parse::<f64>()
                            && kern < -180.0
                        {
                            pending_arr.push(" ".to_string());
                        }
                        num_buf.clear();
                    }
                    i += 1;
                    continue;
                }
                i += 1;
            }
            if i < data.len() && data[i] == b']' {
                i += 1;
            }
            continue;
        }

        // Read operator or keyword token
        let start = i;
        while i < data.len()
            && !data[i].is_ascii_whitespace()
            && !matches!(data[i], b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'%')
        {
            i += 1;
        }
        if i == start {
            i += 1;
            continue;
        }
        let tok = &data[start..i];
        match tok {
            b"BT" => {
                in_text = true;
            }
            b"ET" => {
                in_text = false;
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            b"Tj" | b"'" | b"\"" if in_text => {
                if (tok == b"'" || tok == b"\"") && !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                if let Some(bytes) = pending_str.take() {
                    out.push_str(&decode_pdf_bytes_text(&bytes, cmap_opt));
                }
            }
            b"TJ" if in_text => {
                for seg in pending_arr.drain(..) {
                    out.push_str(&seg);
                }
            }
            b"T*" | b"Td" | b"TD" | b"Tm" if in_text && !out.is_empty() && !out.ends_with('\n') => {
                out.push('\n');
            }
            _ => {}
        }
    }

    // Normalize blank lines cleanly.
    let mut lines = Vec::new();
    let mut prev_blank = false;
    for line in out.lines() {
        let cleaned: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if cleaned.is_empty() {
            if !prev_blank && !lines.is_empty() {
                lines.push(String::new());
                prev_blank = true;
            }
        } else {
            lines.push(cleaned);
            prev_blank = false;
        }
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}
