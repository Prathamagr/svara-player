//! Pure-Rust, read-only SQLite 3 file format B-tree parser (no C library).
//!
//! Implements table B-tree traversal (interior `0x05`, leaf `0x0d`), payload
//! overflow page chains, serial-type record decoding and UTF-8 / UTF-16 text
//! decoding per <https://www.sqlite.org/fileformat2.html>.

use crate::error::{CoreError, CoreResult};
use std::collections::{BTreeMap, HashSet};

const MAGIC: &[u8; 16] = b"SQLite format 3\0";
const MAX_VISITED_PAGES: usize = 1_000_000;
const MAX_TOTAL_CELLS: usize = 5_000_000;

#[derive(Debug, Clone, PartialEq)]
pub enum SqliteValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl SqliteValue {
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            SqliteValue::Integer(v) => Some(*v),
            SqliteValue::Real(v) => Some(*v as i64),
            SqliteValue::Text(s) => s.trim().parse::<i64>().ok(),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            SqliteValue::Integer(v) => Some(*v as f64),
            SqliteValue::Real(v) => Some(*v),
            SqliteValue::Text(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            SqliteValue::Text(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        self.as_i64().and_then(|v| u64::try_from(v).ok()).or_else(|| self.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
    }

    pub fn to_text_lossy(&self) -> Option<String> {
        match self {
            SqliteValue::Null => None,
            SqliteValue::Integer(v) => Some(v.to_string()),
            SqliteValue::Real(v) => Some(v.to_string()),
            SqliteValue::Text(s) => Some(s.clone()),
            SqliteValue::Blob(b) => Some(String::from_utf8_lossy(b).into_owned()),
        }
    }
}

pub struct SqliteDatabase<'a> {
    bytes: &'a [u8],
    page_size: usize,
    usable_size: usize,
    text_encoding: u32,
}

struct TableInfo {
    rootpage: u32,
    columns: Vec<String>,
    rowid_pk_col: Option<usize>,
}

impl<'a> SqliteDatabase<'a> {
    pub fn open(bytes: &'a [u8]) -> CoreResult<Self> {
        if bytes.len() < 100 || &bytes[..16] != MAGIC {
            return Err(CoreError::Sqlite("invalid SQLite header magic or truncated file".into()));
        }
        let raw_ps = u16::from_be_bytes([bytes[16], bytes[17]]);
        let page_size = if raw_ps == 1 { 65_536usize } else { raw_ps as usize };
        if !(512..=65_536).contains(&page_size) || !page_size.is_power_of_two() {
            return Err(CoreError::Sqlite(format!("invalid page size {page_size}")));
        }
        let reserved = bytes[20] as usize;
        if page_size < reserved + 480 {
            return Err(CoreError::Sqlite("reserved space too large for page size".into()));
        }
        if bytes.len() < page_size {
            return Err(CoreError::Sqlite("file shorter than one page".into()));
        }
        let raw_enc = u32::from_be_bytes([bytes[56], bytes[57], bytes[58], bytes[59]]);
        let text_encoding = match raw_enc {
            0 | 1 => 1,
            2 => 2,
            3 => 3,
            other => return Err(CoreError::Sqlite(format!("unsupported text encoding {other}"))),
        };
        Ok(Self { bytes, page_size, usable_size: page_size - reserved, text_encoding })
    }

    pub fn page_size(&self) -> usize {
        self.page_size
    }

    pub fn table_names(&self) -> CoreResult<Vec<String>> {
        let mut names = Vec::new();
        for row in self.master_rows()? {
            let kind = row.first().and_then(|v| v.as_str()).unwrap_or("");
            let name = match row.get(1).and_then(|v| v.as_str()) {
                Some(n) => n.to_string(),
                None => continue,
            };
            if kind.eq_ignore_ascii_case("table") && !name.starts_with("sqlite_") && !names.contains(&name) {
                names.push(name);
            }
        }
        Ok(names)
    }

    pub fn table_columns(&self, table: &str) -> CoreResult<Vec<String>> {
        let info = self.find_table(table)?;
        Ok(info.columns)
    }

    pub fn read_table_rows(&self, table: &str) -> CoreResult<Vec<BTreeMap<String, SqliteValue>>> {
        let info = self.find_table(table)?;
        if info.columns.is_empty() {
            return Ok(Vec::new());
        }
        let mut rows = Vec::new();
        let mut visited = HashSet::new();
        let mut budget = MAX_TOTAL_CELLS;
        self.walk_table_btree(info.rootpage, &mut visited, &mut budget, &mut |rowid, values| {
            let mut map = BTreeMap::new();
            for (i, col) in info.columns.iter().enumerate() {
                let mut v = values.get(i).cloned().unwrap_or(SqliteValue::Null);
                if Some(i) == info.rowid_pk_col && v == SqliteValue::Null {
                    v = SqliteValue::Integer(rowid);
                }
                map.insert(col.clone(), v);
            }
            rows.push(map);
        })?;
        Ok(rows)
    }

    fn find_table(&self, table: &str) -> CoreResult<TableInfo> {
        let rows = self.master_rows()?;
        let mut fallback = None;
        for row in rows {
            let kind = row.first().and_then(|v| v.as_str()).unwrap_or("");
            if !kind.eq_ignore_ascii_case("table") {
                continue;
            }
            let name = row.get(1).and_then(|v| v.as_str()).unwrap_or("");
            if name == table {
                return Self::build_table_info(&row);
            }
            if name.eq_ignore_ascii_case(table) && fallback.is_none() {
                fallback = Some(row);
            }
        }
        if let Some(row) = fallback {
            return Self::build_table_info(&row);
        }
        Err(CoreError::Sqlite(format!("table '{table}' not found in sqlite_master")))
    }

    fn build_table_info(row: &[SqliteValue]) -> CoreResult<TableInfo> {
        let rootpage_i64 = row.get(3).and_then(|v| v.as_i64()).unwrap_or(0);
        if rootpage_i64 <= 0 || rootpage_i64 > u32::MAX as i64 {
            return Err(CoreError::Sqlite(format!("invalid root page {rootpage_i64}")));
        }
        let sql = row.get(4).and_then(|v| v.as_str()).unwrap_or("");
        let (columns, rowid_pk_col) = parse_create_table_columns(sql);
        Ok(TableInfo { rootpage: rootpage_i64 as u32, columns, rowid_pk_col })
    }

    fn master_rows(&self) -> CoreResult<Vec<Vec<SqliteValue>>> {
        let mut rows = Vec::new();
        let mut visited = HashSet::new();
        let mut budget = MAX_TOTAL_CELLS;
        self.walk_table_btree(1, &mut visited, &mut budget, &mut |_rowid, values| rows.push(values))?;
        Ok(rows)
    }

    fn page_start(&self, pgno: u32) -> CoreResult<usize> {
        if pgno == 0 {
            return Err(CoreError::Sqlite("page number 0 is invalid".into()));
        }
        let start = (pgno as usize - 1)
            .checked_mul(self.page_size)
            .ok_or_else(|| CoreError::Sqlite("page offset overflow".into()))?;
        if start + self.page_size > self.bytes.len() {
            return Err(CoreError::Sqlite(format!("page {pgno} beyond end of file")));
        }
        Ok(start)
    }

    fn walk_table_btree(
        &self,
        pgno: u32,
        visited: &mut HashSet<u32>,
        budget: &mut usize,
        cb: &mut dyn FnMut(i64, Vec<SqliteValue>),
    ) -> CoreResult<()> {
        if visited.len() >= MAX_VISITED_PAGES {
            return Err(CoreError::Sqlite("maximum visited pages exceeded".into()));
        }
        if !visited.insert(pgno) {
            // Already visited (or a cycle in a corrupt DB) — stop recursion safely.
            return Ok(());
        }
        let start = self.page_start(pgno)?;
        let hdr = start + if pgno == 1 { 100 } else { 0 };
        if hdr + 8 > start + self.page_size {
            return Err(CoreError::Sqlite("page header out of bounds".into()));
        }
        let page_type = self.bytes[hdr];
        let cell_count = u16::from_be_bytes([self.bytes[hdr + 3], self.bytes[hdr + 4]]) as usize;
        let (header_len, interior) = match page_type {
            0x05 => (12usize, true),
            0x0d => (8usize, false),
            other => return Err(CoreError::Sqlite(format!("unexpected table btree page type 0x{other:02x}"))),
        };
        let ptr_array = hdr + header_len;
        if ptr_array + cell_count * 2 > start + self.page_size {
            return Err(CoreError::Sqlite("cell pointer array out of bounds".into()));
        }
        if *budget < cell_count + 1 {
            return Err(CoreError::Sqlite("cell visit budget exceeded".into()));
        }

        let mut rightmost = 0u32;
        if interior {
            let off = hdr + 8;
            rightmost = u32::from_be_bytes([
                self.bytes[off],
                self.bytes[off + 1],
                self.bytes[off + 2],
                self.bytes[off + 3],
            ]);
        }

        for i in 0..cell_count {
            *budget -= 1;
            let p_off = ptr_array + i * 2;
            let cell_rel = u16::from_be_bytes([self.bytes[p_off], self.bytes[p_off + 1]]) as usize;
            let cell = start + cell_rel;
            if cell >= start + self.page_size {
                return Err(CoreError::Sqlite("cell pointer outside page".into()));
            }
            if interior {
                if cell + 4 > start + self.page_size {
                    return Err(CoreError::Sqlite("interior cell truncated".into()));
                }
                let child = u32::from_be_bytes([
                    self.bytes[cell],
                    self.bytes[cell + 1],
                    self.bytes[cell + 2],
                    self.bytes[cell + 3],
                ]);
                self.walk_table_btree(child, visited, budget, cb)?;
            } else {
                let (payload_size, n1) = read_varint(self.bytes, cell, start + self.page_size)?;
                let (rowid_raw, n2) =
                    read_varint(self.bytes, cell + n1, start + self.page_size)?;
                let rowid = rowid_raw as i64;
                let payload_start = cell + n1 + n2;
                let local = self.local_payload_size(payload_size);
                let local_usize = usize::try_from(local)
                    .map_err(|_| CoreError::Sqlite("local payload size overflow".into()))?;
                if payload_start + local_usize > start + self.usable_size {
                    return Err(CoreError::Sqlite("cell local payload beyond usable page size".into()));
                }
                let payload = self.read_payload(payload_start, local_usize, payload_size)?;
                let values = self.parse_record(&payload)?;
                cb(rowid, values);
            }
        }

        if interior && rightmost != 0 {
            self.walk_table_btree(rightmost, visited, budget, cb)?;
        }
        Ok(())
    }

    fn local_payload_size(&self, p: u64) -> u64 {
        let u = self.usable_size as u64;
        let x = u.saturating_sub(35);
        if p <= x {
            return p;
        }
        let m = ((u.saturating_sub(12)) * 32 / 255).saturating_sub(23);
        let k = m + ((p.saturating_sub(m)) % (u - 4));
        if k <= x { k } else { m }
    }

    fn read_payload(&self, local_start: usize, local: usize, total: u64) -> CoreResult<Vec<u8>> {
        if total > 128 * 1024 * 1024 {
            return Err(CoreError::Sqlite("refusing unreasonably large cell payload".into()));
        }
        let mut out = Vec::with_capacity((total as usize).min(16 * 1024 * 1024));
        out.extend_from_slice(&self.bytes[local_start..local_start + local]);
        let mut remaining = total.saturating_sub(local as u64);
        if remaining == 0 {
            return Ok(out);
        }
        let next_off = local_start + local;
        let mut next_pgno = u32::from_be_bytes([
            self.bytes[next_off],
            self.bytes[next_off + 1],
            self.bytes[next_off + 2],
            self.bytes[next_off + 3],
        ]);
        let max_pages = self.bytes.len() / self.page_size + 1;
        let mut steps = 0usize;
        while remaining > 0 && next_pgno != 0 {
            steps += 1;
            if steps > max_pages {
                return Err(CoreError::Sqlite("overflow page cycle detected".into()));
            }
            let start = self.page_start(next_pgno)?;
            let data_avail = self.usable_size - 4;
            let take = (remaining as usize).min(data_avail);
            out.extend_from_slice(&self.bytes[start + 4..start + 4 + take]);
            remaining -= take as u64;
            next_pgno = u32::from_be_bytes([
                self.bytes[start],
                self.bytes[start + 1],
                self.bytes[start + 2],
                self.bytes[start + 3],
            ]);
        }
        if remaining > 0 {
            return Err(CoreError::Sqlite("overflow chain ended early".into()));
        }
        Ok(out)
    }

    fn parse_record(&self, payload: &[u8]) -> CoreResult<Vec<SqliteValue>> {
        let (hdr_size_raw, n) = read_varint(payload, 0, payload.len())?;
        let hdr_size = usize::try_from(hdr_size_raw)
            .map_err(|_| CoreError::Sqlite("record header size overflow".into()))?;
        if hdr_size > payload.len() || hdr_size < n {
            return Err(CoreError::Sqlite("invalid record header size".into()));
        }
        let mut serials = Vec::new();
        let mut pos = n;
        while pos < hdr_size {
            let (st, used) = read_varint(payload, pos, hdr_size)?;
            serials.push(st);
            pos += used;
        }
        let mut body = hdr_size;
        let mut values = Vec::with_capacity(serials.len());
        for st in serials {
            let size = serial_type_size(st)?;
            if body + size > payload.len() {
                return Err(CoreError::Sqlite("record body truncated".into()));
            }
            let slice = &payload[body..body + size];
            let val = match st {
                0 | 10 | 11 => SqliteValue::Null,
                1..=6 => SqliteValue::Integer(read_signed_be(slice)),
                7 => {
                    let arr: [u8; 8] = slice.try_into().map_err(|_| CoreError::Sqlite("bad f64".into()))?;
                    SqliteValue::Real(f64::from_be_bytes(arr))
                }
                8 => SqliteValue::Integer(0),
                9 => SqliteValue::Integer(1),
                s if s >= 12 && s % 2 == 0 => SqliteValue::Blob(slice.to_vec()),
                s if s >= 13 => SqliteValue::Text(self.decode_text(slice)),
                _ => SqliteValue::Null,
            };
            values.push(val);
            body += size;
        }
        Ok(values)
    }

    fn decode_text(&self, bytes: &[u8]) -> String {
        match self.text_encoding {
            2 => {
                let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                String::from_utf16_lossy(&units)
            }
            3 => {
                let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                String::from_utf16_lossy(&units)
            }
            _ => String::from_utf8_lossy(bytes).into_owned(),
        }
    }
}

fn serial_type_size(st: u64) -> CoreResult<usize> {
    match st {
        0 | 8 | 9 | 10 | 11 => Ok(0),
        1 => Ok(1),
        2 => Ok(2),
        3 => Ok(3),
        4 => Ok(4),
        5 => Ok(6),
        6 | 7 => Ok(8),
        s if s >= 12 => {
            let n = if s % 2 == 0 { (s - 12) / 2 } else { (s - 13) / 2 };
            usize::try_from(n).map_err(|_| CoreError::Sqlite("serial size overflow".into()))
        }
        _ => Err(CoreError::Sqlite(format!("unsupported serial type {st}"))),
    }
}

fn read_signed_be(bytes: &[u8]) -> i64 {
    let mut v: u64 = 0;
    for &b in bytes {
        v = (v << 8) | b as u64;
    }
    if bytes.len() < 8 && !bytes.is_empty() && (bytes[0] & 0x80) != 0 {
        v |= u64::MAX << (bytes.len() * 8);
    }
    v as i64
}

fn read_varint(buf: &[u8], pos: usize, limit: usize) -> CoreResult<(u64, usize)> {
    if pos >= limit || limit > buf.len() {
        return Err(CoreError::Sqlite("varint read out of bounds".into()));
    }
    let mut value: u64 = 0;
    for i in 0..9 {
        let idx = pos + i;
        if idx >= limit || idx >= buf.len() {
            return Err(CoreError::Sqlite("truncated varint".into()));
        }
        let b = buf[idx];
        if i == 8 {
            value = (value << 8) | b as u64;
            return Ok((value, 9));
        }
        value = (value << 7) | (b & 0x7f) as u64;
        if b & 0x80 == 0 {
            return Ok((value, i + 1));
        }
    }
    Err(CoreError::Sqlite("invalid varint".into()))
}

/// Parses a `CREATE TABLE` statement into `(column_names, rowid_alias_index)`.
pub(crate) fn parse_create_table_columns(sql: &str) -> (Vec<String>, Option<usize>) {
    let chars: Vec<char> = sql.chars().collect();
    let mut i = 0usize;
    let mut open_idx = None;
    let mut quote: Option<char> = None;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            if q == ']' {
                if c == ']' {
                    quote = None;
                }
            } else if c == q {
                if i + 1 < chars.len() && chars[i + 1] == q && q != ']' {
                    i += 2;
                    continue;
                }
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            '"' | '`' | '\'' => quote = Some(c),
            '[' => quote = Some(']'),
            '(' => {
                open_idx = Some(i);
                break;
            }
            _ => {}
        }
        i += 1;
    }
    let Some(start) = open_idx else { return (Vec::new(), None) };
    let mut depth = 0i32;
    let mut end = chars.len();
    let mut j = start;
    quote = None;
    while j < chars.len() {
        let c = chars[j];
        if let Some(q) = quote {
            if q == ']' {
                if c == ']' {
                    quote = None;
                }
            } else if c == q {
                if j + 1 < chars.len() && chars[j + 1] == q {
                    j += 2;
                    continue;
                }
                quote = None;
            }
            j += 1;
            continue;
        }
        match c {
            '"' | '`' | '\'' => quote = Some(c),
            '[' => quote = Some(']'),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    end = j;
                    break;
                }
            }
            _ => {}
        }
        j += 1;
    }
    if end <= start + 1 {
        return (Vec::new(), None);
    }
    let inner: String = chars[start + 1..end].iter().collect();
    let items = split_top_level_commas(&inner);

    let mut columns = Vec::new();
    let mut pk_idx = None;
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (name, token_len, quoted) = match parse_identifier_prefix(trimmed) {
            Some(t) => t,
            None => continue,
        };
        if !quoted {
            let upper = name.to_ascii_uppercase();
            if matches!(upper.as_str(), "PRIMARY" | "UNIQUE" | "CHECK" | "FOREIGN" | "CONSTRAINT" | "EXCLUDE") {
                continue;
            }
        }
        let rest = trimmed[token_len..].to_ascii_uppercase();
        let tokens: Vec<&str> = rest.split(|c: char| !c.is_ascii_alphanumeric()).filter(|s| !s.is_empty()).collect();
        let has_integer = tokens.first().map(|t| *t == "INTEGER").unwrap_or(false);
        let has_pk = tokens.windows(2).any(|w| w[0] == "PRIMARY" && w[1] == "KEY");
        let is_desc_pk = rest.contains("PRIMARY KEY DESC");
        if has_integer && has_pk && !is_desc_pk && pk_idx.is_none() {
            pk_idx = Some(columns.len());
        }
        columns.push(name);
    }
    (columns, pk_idx)
}

fn split_top_level_commas(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            cur.push(c);
            if q == ']' {
                if c == ']' {
                    quote = None;
                }
            } else if c == q {
                if i + 1 < chars.len() && chars[i + 1] == q {
                    cur.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            '"' | '`' | '\'' => {
                quote = Some(c);
                cur.push(c);
            }
            '[' => {
                quote = Some(']');
                cur.push(c);
            }
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
        i += 1;
    }
    parts.push(cur);
    parts
}

/// Returns `(identifier, byte_length_consumed, was_quoted)`.
fn parse_identifier_prefix(s: &str) -> Option<(String, usize, bool)> {
    let mut it = s.chars();
    let first = it.next()?;
    match first {
        '"' | '`' | '\'' => {
            let mut out = String::new();
            let mut consumed = first.len_utf8();
            let rest: Vec<char> = s[consumed..].chars().collect();
            let mut idx = 0usize;
            while idx < rest.len() {
                let c = rest[idx];
                consumed += c.len_utf8();
                if c == first {
                    if idx + 1 < rest.len() && rest[idx + 1] == first {
                        out.push(first);
                        consumed += first.len_utf8();
                        idx += 2;
                        continue;
                    }
                    return Some((out, consumed, true));
                }
                out.push(c);
                idx += 1;
            }
            Some((out, consumed, true))
        }
        '[' => {
            let mut out = String::new();
            let mut consumed = 1usize;
            for c in s[1..].chars() {
                consumed += c.len_utf8();
                if c == ']' {
                    return Some((out, consumed, true));
                }
                out.push(c);
            }
            Some((out, consumed, true))
        }
        _ => {
            let end = s.find(|c: char| c.is_whitespace() || c == '(' || c == ')').unwrap_or(s.len());
            if end == 0 {
                return None;
            }
            Some((s[..end].to_string(), end, false))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_xiaomi_sample_fixture() {
        let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/xiaomi_player_sample.db"));
        let db = SqliteDatabase::open(bytes).expect("open sample db");
        let names = db.table_names().unwrap();
        assert!(names.contains(&"audio".to_string()));
        assert!(names.contains(&"folders".to_string()));
        assert!(!names.iter().any(|n| n.starts_with("sqlite_")));

        let cols = db.table_columns("audio").unwrap();
        assert_eq!(cols[0], "_id");
        assert!(cols.contains(&"play_count".to_string()));
        let rows = db.read_table_rows("audio").unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].get("title").and_then(|v| v.as_str()), Some("夜曲"));
        assert_eq!(rows[0].get("play_count").and_then(|v| v.as_i64()), Some(42));
        // INTEGER PRIMARY KEY NULL in record body substituted from rowid:
        assert_eq!(rows[0].get("_id").and_then(|v| v.as_i64()), Some(1));
        assert_eq!(rows[2].get("_id").and_then(|v| v.as_i64()), Some(3));
        assert_eq!(db.table_columns("folders").unwrap(), vec!["_id", "folder_name"]);
        assert!(db.table_columns("nonexistent").is_err());
    }

    #[test]
    fn reads_overflow_and_multi_page_btree() {
        let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/overflow_unicode.db"));
        let db = SqliteDatabase::open(bytes).expect("open overflow db");
        assert_eq!(db.page_size(), 1024);
        let rows = db.read_table_rows("tracks").unwrap();
        assert_eq!(rows.len(), 260);
        assert_eq!(rows[0].get("id").and_then(|v| v.as_i64()), Some(0));
        assert_eq!(rows[259].get("id").and_then(|v| v.as_i64()), Some(259));
        for i in [5usize, 130] {
            let b = match rows[i].get("blob_data") {
                Some(SqliteValue::Blob(b)) => b,
                other => panic!("expected blob at {i}, got {other:?}"),
            };
            assert_eq!(b.len(), 256 * 80);
            let expected: Vec<u8> = (0..=255u8).cycle().take(256 * 80).collect();
            assert_eq!(b, &expected);
        }
        let note = rows[200].get("note").and_then(|v| v.as_str()).unwrap();
        let expected_note = "龍が如く🎵🎶 Unicode ümlaut — ".repeat(1600);
        assert!(note.len() > 65_000);
        assert_eq!(note, expected_note);
    }

    #[test]
    fn reads_utf16_database_and_skips_constraints() {
        let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/utf16_songs.db"));
        let db = SqliteDatabase::open(bytes).expect("open utf16 db");
        assert_eq!(db.table_names().unwrap(), vec!["play_history".to_string()]);
        let cols = db.table_columns("play_history").unwrap();
        assert_eq!(cols, vec!["_id", "file_path", "song_name", "artist_name", "times_played", "duration_ms", "add_time"]);
        let rows = db.read_table_rows("play_history").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].get("song_name").and_then(|v| v.as_str()), Some("春の歌🌸"));
        assert_eq!(rows[1].get("artist_name").and_then(|v| v.as_str()), Some("DJ 김"));
        assert_eq!(rows[1].get("times_played").and_then(|v| v.as_i64()), Some(99));
    }

    #[test]
    fn utf16be_encoding_supported() {
        let mut bytes = include_bytes!(concat!(env!("OUT_DIR"), "/utf16_songs.db")).to_vec();
        // Flip header encoding to UTF-16BE and convert all string text bytes is complex,
        // instead directly test decode_text on a synthetic instance.
        bytes[56] = 0;
        bytes[57] = 0;
        bytes[58] = 0;
        bytes[59] = 3;
        let db = SqliteDatabase::open(&bytes).unwrap();
        let s = "Aé龍🎵";
        let raw: Vec<u8> = s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect();
        assert_eq!(db.decode_text(&raw), s);
    }

    #[test]
    fn parses_tricky_ddl_identifiers() {
        let (cols, pk) = parse_create_table_columns(
            r#"CREATE TABLE "weird(name" (
                "select" TEXT DEFAULT 'a,b(c)',
                `col``2` INTEGER PRIMARY KEY AUTOINCREMENT,
                [bracket col] NUMERIC(10,2) CHECK (CHECK_val(`col``2`) > 0),
                plain_col VARCHAR(255) NOT NULL,
                CONSTRAINT pk_cons UNIQUE (plain_col, `col``2`),
                FOREIGN KEY ("select") REFERENCES other(id),
                CHECK (plain_col != 'x,y')
            ) WITHOUT ROWID"#,
        );
        assert_eq!(cols, vec!["select", "col`2", "bracket col", "plain_col"]);
        assert_eq!(pk, Some(1));
    }

    #[test]
    fn rejects_bad_headers_and_corrupt_data_without_panic() {
        assert!(SqliteDatabase::open(&[]).is_err());
        assert!(SqliteDatabase::open(&[0u8; 200]).is_err());
        let mut bad_ps = include_bytes!(concat!(env!("OUT_DIR"), "/xiaomi_player_sample.db")).to_vec();
        bad_ps[16] = 0x07;
        bad_ps[17] = 0x00;
        assert!(SqliteDatabase::open(&bad_ps).is_err());

        // Random slices
        let mut seed = 0x12345678u64;
        for len in [0usize, 10, 99, 100, 512, 4096, 20000] {
            let mut v = vec![0u8; len];
            for b in &mut v {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                *b = seed as u8;
            }
            if len >= 16 {
                v[..16].copy_from_slice(MAGIC);
            }
            if len >= 18 {
                v[16] = 0x10;
                v[17] = 0x00;
            }
            if let Ok(db) = SqliteDatabase::open(&v) {
                if let Ok(names) = db.table_names() {
                    for n in names {
                        let _ = db.table_columns(&n);
                        let _ = db.read_table_rows(&n);
                    }
                }
                let _ = db.read_table_rows("audio");
            }
        }

        // Mutated valid DB bytes — must never panic
        let fixture = include_bytes!(concat!(env!("OUT_DIR"), "/xiaomi_player_sample.db"));
        for trial in 0..400u64 {
            let mut m = fixture.to_vec();
            let mut s = trial.wrapping_mul(6364136223846793005).wrapping_add(1);
            for _ in 0..12 {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                let idx = (s as usize) % m.len();
                m[idx] = (s >> 32) as u8;
            }
            if let Ok(db) = SqliteDatabase::open(&m) {
                if let Ok(names) = db.table_names() {
                    for n in names {
                        let _ = db.table_columns(&n);
                        let _ = db.read_table_rows(&n);
                    }
                }
            }
        }
    }
}
