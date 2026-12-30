//! The beginning of a message, for people to read.

use std::fmt::Write;

use crate::api::Peeked;

/// Most bytes of text that are handed out.
const MOST: usize = 4096;

pub(super) fn peeked(message_type: u32, sender_pid: u32, data: &[u8]) -> Peeked {
    let (text, is_hex, shown) = preview(data);
    Peeked {
        size: data.len() as u64,
        message_type,
        sender_pid,
        text,
        is_hex,
        is_cut: shown < data.len(),
    }
}

/// The text, whether it is hex, and how many bytes of the message it shows.
fn preview(data: &[u8]) -> (String, bool, usize) {
    let start = &data[..data.len().min(MOST)];
    let valid = match std::str::from_utf8(start) {
        Ok(text) => Some(text),
        // Our cut split a character: end before it. That isn't a reason to show hex.
        Err(err) if err.error_len().is_none() && start.len() < data.len() => {
            std::str::from_utf8(&start[..err.valid_up_to()]).ok()
        }
        Err(_) => None,
    };
    if let Some(text) = valid {
        return (text.to_owned(), false, text.len());
    }
    // Two digits per byte, within the same limit.
    let start = &data[..data.len().min(MOST / 2)];
    let mut hex = String::with_capacity(start.len() * 2);
    for byte in start {
        let _ = write!(hex, "{byte:02x}");
    }
    (hex, true, start.len())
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
}
