//! The beginning of a message, for people to read.

use std::fmt::Write;

use crate::api::Peeked;

/// Most bytes of text that are handed out.
const MOST: usize = 4096;

pub(super) fn peeked(message_type: u32, sender_pid: u32, data: &[u8]) -> Peeked {
    let preview = readable(data).unwrap_or_else(|| hex(data));
    Peeked {
        size: data.len() as u64,
        message_type,
        sender_pid,
        text: preview.text,
        is_hex: preview.is_hex,
        is_escaped: preview.is_escaped,
        is_cut: preview.shown < data.len(),
    }
}

struct Preview {
    text: String,
    is_hex: bool,
    is_escaped: bool,
    /// Bytes of the message that `text` covers.
    shown: usize,
}

/// The message as text, with every byte that isn't text as `\x00`: many messages are text behind
/// a binary number. `None` if more than a third of it isn't text.
fn readable(data: &[u8]) -> Option<Preview> {
    let mut text = String::new();
    let mut shown = 0;
    let mut escaped = 0;
    // Every byte makes at least one byte of text, so the limit is reached before this cut,
    // which may split a character.
    'whole: for chunk in data[..data.len().min(MOST + 4)].utf8_chunks() {
        for c in chunk.valid().chars() {
            let mut bytes = [0; 4];
            let bytes = c.encode_utf8(&mut bytes).as_bytes();
            let is_text = !c.is_control() || matches!(c, '\n' | '\r' | '\t');
            if text.len() + bytes.len() * if is_text { 1 } else { 4 } > MOST {
                break 'whole;
            }
            if is_text {
                text.push(c);
            } else {
                escape(bytes, &mut text);
                escaped += bytes.len();
            }
            shown += bytes.len();
        }
        let bytes = chunk.invalid();
        if text.len() + bytes.len() * 4 > MOST {
            break;
        }
        escape(bytes, &mut text);
        escaped += bytes.len();
        shown += bytes.len();
    }
    (escaped * 3 <= shown).then_some(Preview {
        text,
        is_hex: false,
        is_escaped: escaped > 0,
        shown,
    })
}

fn escape(bytes: &[u8], text: &mut String) {
    for byte in bytes {
        let _ = write!(text, "\\x{byte:02x}");
    }
}

fn hex(data: &[u8]) -> Preview {
    // Two digits per byte, within the same limit.
    let start = &data[..data.len().min(MOST / 2)];
    let mut text = String::with_capacity(start.len() * 2);
    for byte in start {
        let _ = write!(text, "{byte:02x}");
    }
    Preview {
        text,
        is_hex: true,
        is_escaped: false,
        shown: start.len(),
    }
}

/// A name for the middle of a sentence. Text that runs from right to left would otherwise pull the
/// words next to it along, so the name gets invisible marks around it, and loses such marks itself.
pub(super) fn isolated(name: &str) -> String {
    if name.is_ascii() {
        return name.to_owned();
    }
    let is_mark = |c| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    format!("\u{2068}{}\u{2069}", name.replace(is_mark, ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_is_whole() {
        let message = peeked(7, 9, "héllo".as_bytes());
        assert_eq!((message.text.as_str(), message.size), ("héllo", 6));
        assert!(!message.is_hex && !message.is_cut);
    }

    #[test]
    fn a_cut_inside_a_character_stays_text() {
        // The two bytes of 'é' straddle the limit.
        let data = format!("{}é tail", "a".repeat(MOST - 1));
        let message = peeked(0, 0, data.as_bytes());
        assert!(!message.is_hex && message.is_cut);
        assert_eq!(message.text, "a".repeat(MOST - 1));
    }

    #[test]
    fn other_bytes_are_hex() {
        let message = peeked(0, 0, &[0, 0xff, 0x10]);
        assert_eq!(message.text, "00ff10");
        assert!(message.is_hex && !message.is_cut);
        // A character that the message itself leaves unfinished is not valid text.
        assert!(peeked(0, 0, &[b'a', 0xc3]).is_hex);
        let long = peeked(0, 0, &vec![0xff; MOST * 2]);
        assert_eq!(long.text.len(), MOST);
        assert!(long.is_cut);
    }

    #[test]
    fn text_behind_a_binary_number_is_readable() {
        let mut data = 0xb1e0_3715_acff_1186_u64.to_be_bytes().to_vec();
        data.extend_from_slice("{\"crc\":4585314,\"words\":[\"grüße\"]}\n".as_bytes());
        let message = peeked(1, 2, &data);
        let expected =
            "\\xb1\\xe07\\x15\\xac\\xff\\x11\\x86{\"crc\":4585314,\"words\":[\"grüße\"]}\n";
        assert_eq!(message.text, expected);
        assert!(message.is_escaped && !message.is_hex && !message.is_cut);
        // Zeros are valid UTF-8, but nobody can read them.
        assert!(peeked(0, 0, &[0; 8]).is_hex);
    }

    #[test]
    fn escapes_stay_within_the_limit() {
        let data = b"abc\0".repeat(MOST);
        let message = peeked(0, 0, &data);
        // Seven letters for every four bytes, and one letter more fits.
        assert_eq!(message.text, "abc\\x00".repeat(585) + "a");
        assert_eq!(message.text.len(), MOST);
        assert!(message.is_escaped && message.is_cut);
        let empty = peeked(0, 0, &[]);
        assert!(empty.text.is_empty() && !empty.is_hex && !empty.is_cut);
    }
}
