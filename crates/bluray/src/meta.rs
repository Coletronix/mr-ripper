//! Minimal, panic-free parser for `BDMV/META/DL/bdmt_*.xml` disc title metadata.

use mrr_core::DiscFs;

/// Read the disc's metadata title from `BDMV/META/DL/bdmt_*.xml`, preferring English.
pub fn read_meta_title(fs: &mut dyn DiscFs) -> Option<String> {
    let entries = fs.list("BDMV/META/DL").ok()?;
    let mut xml_files: Vec<String> = entries
        .into_iter()
        .filter(|e| {
            let lower = e.name.to_ascii_lowercase();
            !e.is_dir && lower.starts_with("bdmt_") && lower.ends_with(".xml")
        })
        .map(|e| e.name)
        .collect();

    // Prefer English (`bdmt_eng.xml`), then alphabetical order for deterministic output.
    xml_files.sort_by(|a, b| {
        let a_eng = a.eq_ignore_ascii_case("bdmt_eng.xml");
        let b_eng = b.eq_ignore_ascii_case("bdmt_eng.xml");
        b_eng.cmp(&a_eng).then_with(|| a.cmp(b))
    });

    for name in xml_files {
        let path = format!("BDMV/META/DL/{name}");
        if let Ok(bytes) = fs.read(&path)
            && let Some(title) = parse_bdmt_xml(&bytes)
        {
            return Some(title);
        }
    }
    None
}

/// Extract `<di:title><di:name>...</di:name></di:title>` (with any namespace prefix or none)
/// from a `bdmt_*.xml` file.
pub fn parse_bdmt_xml(data: &[u8]) -> Option<String> {
    let text = decode_xml_text(data)?;
    let title_body = find_element_body(&text, "title")?;
    let raw_name = find_element_body(title_body, "name")?;
    let decoded = unescape_xml(raw_name.trim());
    let cleaned = decoded.trim().to_owned();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn decode_xml_text(data: &[u8]) -> Option<String> {
    if data.starts_with(&[0xEF, 0xBB, 0xBF]) {
        Some(String::from_utf8_lossy(&data[3..]).into_owned())
    } else if data.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = data[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        String::from_utf16(&units).ok()
    } else if data.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = data[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        String::from_utf16(&units).ok()
    } else {
        Some(String::from_utf8_lossy(data).into_owned())
    }
}

/// Find the inner text of the first XML element whose local name matches `target` (ignoring any
/// namespace prefix like `di:`).
fn find_element_body<'a>(xml: &'a str, target: &str) -> Option<&'a str> {
    let bytes = xml.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let open = xml[i..].find('<')? + i;
        // Skip comments (`<!-- ... -->`) and processing instructions (`<? ... ?>`).
        if xml[open..].starts_with("<!--") {
            let end = xml[open + 4..].find("-->")? + open + 4 + 3;
            i = end;
            continue;
        }
        if xml[open..].starts_with("<?") || xml[open..].starts_with("<!") {
            let end = xml[open..].find('>')? + open + 1;
            i = end;
            continue;
        }
        let close_gt = xml[open..].find('>')? + open;
        let tag_inner = xml[open + 1..close_gt].trim();
        i = close_gt + 1;

        if tag_inner.starts_with('/') || tag_inner.ends_with('/') {
            continue;
        }
        let full_name = tag_inner.split_whitespace().next().unwrap_or("");
        if local_name(full_name) != target {
            continue;
        }

        // Find matching closing tag `</...:target>` or `</target>`.
        let content_start = close_gt + 1;
        let mut scan = content_start;
        while scan < bytes.len() {
            let next_lt = xml[scan..].find('<')? + scan;
            let next_gt = xml[next_lt..].find('>')? + next_lt;
            let inner = xml[next_lt + 1..next_gt].trim();
            if let Some(end_name) = inner.strip_prefix('/')
                && local_name(end_name.trim()) == target
            {
                return Some(&xml[content_start..next_lt]);
            }
            scan = next_gt + 1;
        }
        return None;
    }
    None
}

fn local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

fn unescape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let replacement = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                num if num.starts_with("#x") || num.starts_with("#X") => {
                    u32::from_str_radix(&num[2..], 16).ok().and_then(char::from_u32)
                }
                num if let Some(dec) = num.strip_prefix('#') => {
                    dec.parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = replacement {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}
