//! Browser hostname validation matching the pinned oracle's URL semantics.
//!
//! The oracle parses the configured hostname with the WHATWG URL host parser,
//! rejects protocols, ports, paths, whitespace and non-hostname characters,
//! and returns the normalized hostname (lowercase ASCII, canonical IPv4 or
//! compressed IPv6). This module mirrors those observable decisions without a
//! URL dependency.

/// Validates and normalizes a configured browser hostname.
pub(crate) fn normalize_browser_hostname(value: &str) -> Result<String, ()> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(());
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_whitespace() || matches!(ch, '/' | '\\' | '?' | '#' | '@' | '%'))
    {
        return Err(());
    }
    if trimmed.starts_with('[') && !trimmed.contains(':') {
        return Err(());
    }
    let hostname = if trimmed.len() >= 2 && trimmed.starts_with('[') && trimmed.ends_with(']') {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    if hostname.contains(':') {
        let pieces = parse_ipv6(hostname)?;
        return Ok(serialize_ipv6(&pieces));
    }
    if !hostname.is_ascii() {
        let labels = idna_domain(hostname)?;
        return validate_domain(&labels);
    }
    let lower = hostname.to_ascii_lowercase();
    if ends_in_number(&lower) {
        return parse_ipv4(&lower).ok_or(());
    }
    validate_domain(&lower)
}

fn validate_domain(hostname: &str) -> Result<String, ()> {
    if hostname.len() > 253 {
        return Err(());
    }
    let body = hostname.strip_suffix('.').unwrap_or(hostname);
    if body.is_empty() {
        return Err(());
    }
    for label in body.split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            return Err(());
        }
        if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
            return Err(());
        }
        if !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        {
            return Err(());
        }
    }
    Ok(hostname.to_string())
}

fn ends_in_number(host: &str) -> bool {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.last().is_some_and(|last| last.is_empty()) {
        if parts.len() == 1 {
            return false;
        }
        parts.pop();
    }
    parts.last().is_some_and(|last| {
        !last.is_empty()
            && (last.bytes().all(|byte| byte.is_ascii_digit()) || parse_ipv4_number(last).is_some())
    })
}

fn parse_ipv4_number(part: &str) -> Option<u64> {
    if part.is_empty() {
        return None;
    }
    let (radix, digits) = if part.len() >= 2 && (part.starts_with("0x") || part.starts_with("0X")) {
        (16u64, &part[2..])
    } else if part.len() >= 2 && part.starts_with('0') {
        (8, &part[1..])
    } else {
        (10, part)
    };
    if digits.is_empty() {
        return Some(0);
    }
    let mut value: u128 = 0;
    for ch in digits.chars() {
        let digit = ch.to_digit(radix as u32)?;
        value = value
            .checked_mul(u128::from(radix))?
            .checked_add(u128::from(digit))?;
        if value > u128::from(u64::MAX) {
            return None;
        }
    }
    Some(value as u64)
}

fn parse_ipv4(host: &str) -> Option<String> {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.len() > 1 && parts.last() == Some(&"") {
        parts.pop();
    }
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut numbers = Vec::with_capacity(parts.len());
    for part in parts {
        numbers.push(parse_ipv4_number(part)?);
    }
    if numbers[..numbers.len() - 1]
        .iter()
        .any(|number| *number > 255)
    {
        return None;
    }
    let last = *numbers.last()?;
    let limit = 256u64.pow((5 - numbers.len()) as u32);
    if last >= limit {
        return None;
    }
    let mut ipv4 = last;
    for (index, number) in numbers[..numbers.len() - 1].iter().enumerate() {
        ipv4 += number * 256u64.pow((3 - index) as u32);
    }
    Some(format!(
        "{}.{}.{}.{}",
        (ipv4 >> 24) & 0xff,
        (ipv4 >> 16) & 0xff,
        (ipv4 >> 8) & 0xff,
        ipv4 & 0xff
    ))
}

fn hex_value(byte: u8) -> Option<u32> {
    match byte {
        b'0'..=b'9' => Some(u32::from(byte - b'0')),
        b'a'..=b'f' => Some(u32::from(byte - b'a') + 10),
        b'A'..=b'F' => Some(u32::from(byte - b'A') + 10),
        _ => None,
    }
}

fn parse_ipv6(input: &str) -> Result<[u16; 8], ()> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    if len < 2 {
        return Err(());
    }
    let mut address = [0u16; 8];
    let mut piece_index: usize = 0;
    let mut compress: Option<usize> = None;
    let mut pointer: usize = 0;
    if bytes[0] == b':' {
        if bytes[1] != b':' {
            return Err(());
        }
        pointer += 2;
        piece_index += 1;
        compress = Some(piece_index);
    }
    while pointer < len {
        if piece_index == 8 {
            return Err(());
        }
        if bytes[pointer] == b':' {
            if compress.is_some() {
                return Err(());
            }
            pointer += 1;
            piece_index += 1;
            compress = Some(piece_index);
            continue;
        }
        let mut value: u32 = 0;
        let mut length = 0;
        while length < 4 && pointer < len && hex_value(bytes[pointer]).is_some() {
            value = value * 16 + hex_value(bytes[pointer]).ok_or(())?;
            pointer += 1;
            length += 1;
        }
        if pointer < len && bytes[pointer] == b'.' {
            if length == 0 {
                return Err(());
            }
            pointer -= length;
            if piece_index > 6 {
                return Err(());
            }
            let mut numbers_seen = 0;
            while pointer < len {
                let mut ipv4_piece: Option<u32> = None;
                if numbers_seen > 0 {
                    if bytes[pointer] == b'.' {
                        pointer += 1;
                    } else {
                        return Err(());
                    }
                }
                if pointer >= len || !bytes[pointer].is_ascii_digit() {
                    return Err(());
                }
                while pointer < len && bytes[pointer].is_ascii_digit() {
                    let number = u32::from(bytes[pointer] - b'0');
                    let next = match ipv4_piece {
                        Some(current) => current * 10 + number,
                        None => number,
                    };
                    if next > 255 {
                        return Err(());
                    }
                    ipv4_piece = Some(next);
                    pointer += 1;
                }
                let piece = ipv4_piece.ok_or(())?;
                address[piece_index] = address[piece_index] * 256 + piece as u16;
                numbers_seen += 1;
                if numbers_seen == 2 || numbers_seen == 4 {
                    piece_index += 1;
                }
                if numbers_seen == 4 {
                    break;
                }
            }
            if numbers_seen != 4 {
                return Err(());
            }
            break;
        } else if pointer < len {
            if bytes[pointer] == b':' {
                pointer += 1;
                if pointer >= len {
                    return Err(());
                }
            } else {
                return Err(());
            }
        }
        address[piece_index] = value as u16;
        piece_index += 1;
    }
    if let Some(compress) = compress {
        let mut swaps = piece_index.saturating_sub(compress);
        piece_index = 7;
        while piece_index != 0 && swaps > 0 {
            address.swap(piece_index, compress + swaps - 1);
            piece_index -= 1;
            swaps -= 1;
        }
    } else if piece_index != 8 {
        return Err(());
    }
    Ok(address)
}

fn serialize_ipv6(pieces: &[u16; 8]) -> String {
    let mut best_start: Option<usize> = None;
    let mut best_len = 0usize;
    let mut current_start: Option<usize> = None;
    let mut current_len = 0usize;
    for (index, piece) in pieces.iter().enumerate() {
        if *piece == 0 {
            if current_start.is_none() {
                current_start = Some(index);
                current_len = 0;
            }
            current_len += 1;
            if current_len > best_len {
                best_len = current_len;
                best_start = current_start;
            }
        } else {
            current_start = None;
            current_len = 0;
        }
    }
    if best_len < 2 {
        best_start = None;
    }
    let mut output = String::new();
    let mut index = 0usize;
    while index < 8 {
        if best_start == Some(index) {
            output.push_str("::");
            index += best_len;
        } else {
            if !output.is_empty() && !output.ends_with(':') {
                output.push(':');
            }
            output.push_str(&format!("{:x}", pieces[index]));
            index += 1;
        }
    }
    output
}

/// Minimal IDNA/punycode encoder for ASCII-compatible lowercase mapping.
fn idna_domain(hostname: &str) -> Result<String, ()> {
    let mut labels = Vec::new();
    for label in hostname.split('.') {
        if label.is_ascii() {
            labels.push(label.to_ascii_lowercase());
        } else {
            let lower = label.to_lowercase();
            labels.push(punycode_label(&lower)?);
        }
    }
    Ok(labels.join("."))
}

fn punycode_label(label: &str) -> Result<String, ()> {
    if label.is_empty() {
        return Err(());
    }
    const BASE: u32 = 36;
    const TMIN: u32 = 1;
    const TMAX: u32 = 26;
    const SKEW: u32 = 38;
    const DAMP: u32 = 700;
    const INITIAL_BIAS: u32 = 72;
    const INITIAL_N: u32 = 128;
    fn adapt(mut delta: u32, num_points: u32, first_time: bool) -> u32 {
        delta = if first_time { delta / DAMP } else { delta / 2 };
        delta += delta / num_points;
        let mut k = 0;
        while delta > ((BASE - TMIN) * TMAX) / 2 {
            delta /= BASE - TMIN;
            k += BASE;
        }
        k + (((BASE - TMIN + 1) * delta) / (delta + SKEW))
    }
    fn encode_digit(digit: u32) -> char {
        if digit < 26 {
            (b'a' + digit as u8) as char
        } else {
            (b'0' + (digit - 26) as u8) as char
        }
    }
    let chars: Vec<char> = label.chars().collect();
    let mut output: String = chars
        .iter()
        .filter(|ch| ch.is_ascii())
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    let basic_count = output.len() as u32;
    let mut handled = basic_count;
    if handled > 0 {
        output.push('-');
    }
    let mut n = INITIAL_N;
    let mut delta = 0u32;
    let mut bias = INITIAL_BIAS;
    while (handled as usize) < chars.len() {
        let next = chars
            .iter()
            .map(|ch| *ch as u32)
            .filter(|code| *code >= n)
            .min()
            .ok_or(())?;
        delta = delta
            .checked_add((next - n).checked_mul(handled + 1).ok_or(())?)
            .ok_or(())?;
        n = next;
        for ch in &chars {
            let code = *ch as u32;
            if code < n {
                delta = delta.checked_add(1).ok_or(())?;
            } else if code == n {
                let mut q = delta;
                let mut k = BASE;
                loop {
                    let t = if k <= bias {
                        TMIN
                    } else if k >= bias + TMAX {
                        TMAX
                    } else {
                        k - bias
                    };
                    if q < t {
                        break;
                    }
                    output.push(encode_digit(t + ((q - t) % (BASE - t))));
                    q = (q - t) / (BASE - t);
                    k += BASE;
                }
                output.push(encode_digit(q));
                bias = adapt(delta, handled + 1, handled == basic_count);
                delta = 0;
                handled += 1;
            }
        }
        delta += 1;
        n += 1;
    }
    Ok(format!("xn--{output}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_oracle_acceptance_and_normalization() {
        for (input, expected) in [
            ("127.0.0.1", "127.0.0.1"),
            ("127.0.0.1 ", "127.0.0.1"),
            ("LOCALHOST", "localhost"),
            ("::1", "::1"),
            ("[::1]", "::1"),
            ("::", "::"),
            ("fe80::1", "fe80::1"),
            ("FE80::1", "fe80::1"),
            ("0:0:0:0:0:0:0:1", "::1"),
            ("::ffff:127.0.0.1", "::ffff:7f00:1"),
            ("127.1", "127.0.0.1"),
            ("999", "0.0.3.231"),
            ("0x7f.1", "127.0.0.1"),
            ("a.", "a."),
            ("a.b.", "a.b."),
            ("münchen.de", "xn--mnchen-3ya.de"),
        ] {
            assert_eq!(
                normalize_browser_hostname(input),
                Ok(expected.to_string()),
                "{input}"
            );
        }
        for input in [
            "",
            " ",
            "-5",
            "[]",
            "{}",
            "999.999.999.999",
            "a_b",
            "my_host",
            "a..b",
            "a-.com",
            "-a.com",
            "256.1.1.1",
            "1.2.3.4.5",
            ":",
            "http://x",
            "x/y",
            "a b",
            "[127.0.0.1]",
            "1::2::3",
            ":::",
            "1:2:3:4:5:6:7:8:9",
            "a-.b",
            "a.b:80",
        ] {
            assert!(normalize_browser_hostname(input).is_err(), "{input}");
        }
    }

    #[test]
    fn ends_in_number_treats_any_ascii_digit_label_as_numeric_and_then_rejects_invalid_ipv4() {
        for input in [
            "09",
            "08",
            "0.08",
            "1.08",
            "019",
            "1.2.3.09",
            "1.2.3.08",
            "1.2.3.123456789012345678901234567890",
        ] {
            assert!(ends_in_number(input), "{input}");
            assert!(normalize_browser_hostname(input).is_err(), "{input}");
        }
        for input in ["0.0.0.0", "127.0.0.1", "1.2.3.4"] {
            assert!(ends_in_number(input), "{input}");
            assert_eq!(normalize_browser_hostname(input), Ok(input.to_string()));
        }
        for input in ["example.com", "a.1b"] {
            assert!(!ends_in_number(input), "{input}");
            assert_eq!(normalize_browser_hostname(input), Ok(input.to_string()));
        }
    }
}
