//! Picks OSC sequences of one kind out of a PTY byte stream.
//!
//! - OSC 7501 ("program status"): AI CLIs such as Codex CLI and Antigravity
//!   CLI report their state with `ESC ] 7501 ; <payload> (BEL | ESC \)`.
//! - OSC 8 (hyperlinks): `ESC ] 8 ; <params> ; <uri> (BEL | ESC \)`. Some
//!   CLIs link the files they mention; `file_link_target` picks those out.
//!
//! Sequences can be split across reads, so a scanner keeps a small tail
//! between calls.

const STATUS_START: &[u8] = b"\x1b]7501;";
const LINK_START: &[u8] = b"\x1b]8;";
/// An unterminated sequence longer than this is dropped.
const MAX_PENDING: usize = 8 * 1024;

pub struct OscScanner {
    start: &'static [u8],
    pending: Vec<u8>,
}

impl Default for OscScanner {
    /// A scanner for OSC 7501.
    fn default() -> Self {
        Self::status()
    }
}

impl OscScanner {
    /// Scans for OSC 7501 program-status payloads.
    pub fn status() -> Self {
        Self { start: STATUS_START, pending: Vec::new() }
    }

    /// Scans for OSC 8 hyperlinks; payloads are `<params>;<uri>`.
    pub fn links() -> Self {
        Self { start: LINK_START, pending: Vec::new() }
    }

    /// Feeds the next chunk; returns the payloads of completed sequences.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<String> {
        let start_seq = self.start;
        let mut data = std::mem::take(&mut self.pending);
        data.extend_from_slice(chunk);
        let mut out = Vec::new();
        let mut i = 0;
        loop {
            let Some(rel) = find(&data[i..], start_seq) else {
                // Keep a possible partial start sequence at the end.
                let keep = start_seq.len() - 1;
                let from = data.len().saturating_sub(keep).max(i);
                if data[from..].contains(&0x1b) {
                    let esc = from + data[from..].iter().position(|b| *b == 0x1b).unwrap();
                    self.pending = data[esc..].to_vec();
                }
                break;
            };
            let start = i + rel + start_seq.len();
            match terminator(&data[start..]) {
                Some((end, len)) => {
                    out.push(String::from_utf8_lossy(&data[start..start + end]).to_string());
                    i = start + end + len;
                }
                None => {
                    if data.len() - (start - start_seq.len()) <= MAX_PENDING {
                        self.pending = data[start - start_seq.len()..].to_vec();
                    }
                    break;
                }
            }
        }
        out
    }
}

/// The file a hyperlink payload (`<params>;<uri>`) points to, when it is a
/// local `file://` URI. Returned as the URI; `images::extract_candidates`
/// turns it into a path. Closing sequences (empty URI) give None.
pub fn file_link_target(payload: &str) -> Option<&str> {
    let (_, uri) = payload.split_once(';')?;
    let scheme = uri.get(..7)?;
    scheme.eq_ignore_ascii_case("file://").then_some(uri)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Position and length of the BEL or ST that ends a sequence.
fn terminator(data: &[u8]) -> Option<(usize, usize)> {
    for (i, b) in data.iter().enumerate() {
        if *b == 0x07 {
            return Some((i, 1));
        }
        if *b == 0x1b && data.get(i + 1) == Some(&b'\\') {
            return Some((i, 2));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_sequences_with_both_terminators() {
        let mut s = OscScanner::default();
        let out = s.feed(b"hi\x1b]7501;state=working:app=codex\x07mid\x1b]7501;state=idle:app=codex\x1b\\end");
        assert_eq!(out, vec!["state=working:app=codex", "state=idle:app=codex"]);
    }

    #[test]
    fn ignores_other_osc() {
        let mut s = OscScanner::default();
        assert!(s.feed(b"\x1b]0;title\x07\x1b]9;note\x07").is_empty());
    }

    #[test]
    fn joins_sequences_split_across_reads() {
        let mut s = OscScanner::default();
        assert!(s.feed(b"text\x1b]75").is_empty());
        assert!(s.feed(b"01;state=do").is_empty());
        assert_eq!(s.feed(b"ne:app=antigravity\x07more"), vec!["state=done:app=antigravity"]);
        // Nothing left over afterwards.
        assert!(s.feed(b"plain").is_empty());
        assert!(s.pending.is_empty());
    }

    #[test]
    fn split_inside_the_terminator() {
        let mut s = OscScanner::default();
        assert!(s.feed(b"\x1b]7501;state=idle\x1b").is_empty());
        assert_eq!(s.feed(b"\\"), vec!["state=idle"]);
    }

    #[test]
    fn drops_runaway_sequences() {
        let mut s = OscScanner::default();
        s.feed(b"\x1b]7501;");
        s.feed(&vec![b'x'; MAX_PENDING * 2]);
        assert!(s.pending.len() <= MAX_PENDING + STATUS_START.len());
    }

    #[test]
    fn link_scanner_finds_only_hyperlinks() {
        let mut s = OscScanner::links();
        let out = s.feed(b"\x1b]7501;state=idle\x07\x1b]8;id=a;file:///C:/x/a.png\x1b\\a.png\x1b]8;;\x1b\\");
        assert_eq!(out, vec!["id=a;file:///C:/x/a.png", ";"]);
    }

    #[test]
    fn link_scanner_joins_split_reads() {
        let mut s = OscScanner::links();
        assert!(s.feed(b"x\x1b]").is_empty());
        assert!(s.feed(b"8;;file:///C:/a/").is_empty());
        assert_eq!(s.feed(b"b.png\x07"), vec![";file:///C:/a/b.png"]);
    }

    #[test]
    fn file_link_targets() {
        assert_eq!(file_link_target("id=1;file:///C:/a/b.png"), Some("file:///C:/a/b.png"));
        assert_eq!(file_link_target(";FILE:///C:/a.png"), Some("FILE:///C:/a.png"));
        assert_eq!(file_link_target(";https://example.com/a.png"), None);
        assert_eq!(file_link_target(";"), None);
        assert_eq!(file_link_target("nouri"), None);
    }
}
