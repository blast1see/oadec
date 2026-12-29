//! A pull reader of XML for the `axml` chunk of an untrusted file: start and
//! end tags, attributes and the text before an end tag. It holds one tag at a
//! time, opens nothing, and refuses a document type declaration, which is
//! where XML declares entities and outside files.

use std::io::BufRead;

use super::{CheckError, MAX_DEPTH, MAX_FIELDS, MAX_TAG, MAX_TEXT, too_many, unsupported};

/// What comes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Token {
    /// A start tag: [`Xml::name`] and [`Xml::attribute`] have it. An empty
    /// element gives its end next.
    Start,
    /// An end tag: [`Xml::name`] has it, and [`Xml::text`] the text since the
    /// tag before it.
    End,
    /// The end of the document.
    Eof,
}

/// Why reading ended.
#[derive(Debug)]
pub(super) enum Stop {
    /// The text is not XML from here on.
    Malformed(&'static str),
    Failed(CheckError),
}

impl From<CheckError> for Stop {
    fn from(e: CheckError) -> Self {
        Self::Failed(e)
    }
}

impl From<std::io::Error> for Stop {
    fn from(e: std::io::Error) -> Self {
        Self::Failed(super::reading("axml chunk")(e))
    }
}

#[derive(Debug)]
pub(super) struct Xml<R> {
    from: R,
    /// The line the reader is on.
    pub(super) line: u64,
    tag: Vec<u8>,
    name: String,
    attributes: Vec<(String, String)>,
    text: Vec<u8>,
    /// The names of the open elements, as written.
    open: Vec<Box<[u8]>>,
    /// The tag just read was of an empty element.
    empty: bool,
    /// The root element has begun.
    begun: bool,
}

/// The name without its namespace prefix.
fn local(name: &[u8]) -> String {
    let start = name.iter().rposition(|&b| b == b':').map_or(0, |p| p + 1);
    String::from_utf8_lossy(&name[start..]).into_owned()
}

/// `raw` with its references put in.
fn unescaped(raw: &[u8]) -> Result<String, Stop> {
    let raw = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(raw.len());
    let mut rest = &*raw;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let end = rest
            .find(';')
            .ok_or(Stop::Malformed("a reference without its semicolon"))?;
        let number = |digits: &str, radix| {
            u32::from_str_radix(digits, radix)
                .ok()
                .and_then(char::from_u32)
        };
        let name = &rest[..end];
        out.push(
            match name {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => match name.strip_prefix('#') {
                    Some(n) => match n.strip_prefix('x') {
                        Some(hex) => number(hex, 16),
                        None => number(n, 10),
                    },
                    None => None,
                },
            }
            .ok_or(Stop::Malformed(
                "a reference to an entity XML does not have",
            ))?,
        );
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

const CUT: Stop = Stop::Malformed("it ends inside a tag");

impl<R: BufRead> Xml<R> {
    pub(super) const fn new(from: R) -> Self {
        Self {
            from,
            line: 1,
            tag: Vec::new(),
            name: String::new(),
            attributes: Vec::new(),
            text: Vec::new(),
            open: Vec::new(),
            empty: false,
            begun: false,
        }
    }

    pub(super) fn name(&self) -> &str {
        &self.name
    }

    pub(super) fn attribute(&self, name: &str) -> Option<&str> {
        let found = self.attributes.iter().find(|(n, _)| n == name);
        found.map(|(_, value)| value.as_str())
    }

    /// The text, its white space at either end taken off.
    pub(super) fn text(&self) -> Result<String, Stop> {
        Ok(unescaped(&self.text)?.trim().to_owned())
    }

    /// Passes bytes to `take` up to `end`, which is consumed and not passed.
    /// False at the end of the text.
    fn until(&mut self, end: u8, mut take: impl FnMut(&[u8])) -> Result<bool, Stop> {
        loop {
            let bytes = match self.from.fill_buf() {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            if bytes.is_empty() {
                return Ok(false);
            }
            let at = bytes.iter().position(|&b| b == end);
            let piece = &bytes[..at.unwrap_or(bytes.len())];
            self.line += piece.iter().filter(|&&b| b == b'\n').count() as u64;
            take(piece);
            let used = piece.len() + usize::from(at.is_some());
            self.from.consume(used);
            if at.is_some() {
                return Ok(true);
            }
        }
    }

    /// Reads into `self.tag` until it ends with `end`, whose last byte is
    /// `>`, and takes that off. Only the last `keep` bytes are kept.
    fn through(&mut self, end: &[u8], keep: usize) -> Result<(), Stop> {
        loop {
            let mut tag = std::mem::take(&mut self.tag);
            let whole = self.until(b'>', |piece| {
                tag.extend_from_slice(piece);
                if tag.len() > keep {
                    tag.drain(..tag.len() - keep);
                }
            });
            self.tag = tag;
            if !whole? {
                return Err(CUT);
            }
            self.tag.push(b'>');
            if self.tag.ends_with(end) {
                self.tag.truncate(self.tag.len() - end.len());
                return Ok(());
            }
        }
    }

    pub(super) fn next(&mut self) -> Result<Token, Stop> {
        if std::mem::take(&mut self.empty) {
            self.open.pop();
            return Ok(Token::End);
        }
        self.text.clear();
        loop {
            let mut text = std::mem::take(&mut self.text);
            let mut outside = false;
            let inside = !self.open.is_empty();
            let more = self.until(b'<', |piece| {
                let room = MAX_TEXT.saturating_sub(text.len()).min(piece.len());
                text.extend_from_slice(&piece[..room]);
                outside |= !inside
                    && piece
                        .iter()
                        // a byte order mark, and the zeros a chunk is padded with
                        .any(|b| !b.is_ascii_whitespace() && !matches!(b, 0 | 0xEF | 0xBB | 0xBF));
            });
            self.text = text;
            let more = more?;
            if outside {
                return Err(Stop::Malformed("text outside the root element"));
            }
            if !more {
                return if self.open.is_empty() && self.begun {
                    Ok(Token::Eof)
                } else {
                    Err(Stop::Malformed("it ends before its last element does"))
                };
            }
            self.tag.clear();
            if let Some(token) = self.markup()? {
                return Ok(token);
            }
        }
    }

    /// What follows a `<`; `None` for what is no tag.
    fn markup(&mut self) -> Result<Option<Token>, Stop> {
        let mut quote = None;
        loop {
            let from = self.tag.len();
            let mut tag = std::mem::take(&mut self.tag);
            let whole = self.until(b'>', |piece| {
                let room = (MAX_TAG + 1).saturating_sub(tag.len()).min(piece.len());
                tag.extend_from_slice(&piece[..room]);
            });
            self.tag = tag;
            if !whole? {
                return Err(CUT);
            }
            if self.tag.starts_with(b"!--") {
                self.tag.push(b'>');
                // `<!-->` does not end the comment it begins
                if self.tag.len() < 6 || !self.tag.ends_with(b"-->") {
                    self.tag.drain(..3);
                    self.through(b"-->", MAX_TEXT)?;
                }
                return Ok(None);
            }
            if self.tag.starts_with(b"![CDATA[") {
                // nothing that is read is written so
                self.tag.push(b'>');
                if !self.tag.ends_with(b"]]>") {
                    self.through(b"]]>", MAX_TEXT)?;
                }
                return Ok(None);
            }
            if self.tag.starts_with(b"?") {
                self.tag.push(b'>');
                if !self.tag.ends_with(b"?>") {
                    self.through(b"?>", MAX_TEXT)?;
                }
                return Ok(None);
            }
            if self.tag.starts_with(b"!") {
                return Err(unsupported(
                    "the axml chunk has a document type declaration, which is not read",
                )
                .into());
            }
            if self.tag.len() > MAX_TAG {
                return Err(too_many("bytes of an XML tag", MAX_TAG).into());
            }
            // a `>` between quotes is part of the value
            for &b in &self.tag[from..] {
                match quote {
                    Some(q) if q == b => quote = None,
                    None if b == b'"' || b == b'\'' => quote = Some(b),
                    None if b == b'<' => return Err(Stop::Malformed("a tag inside a tag")),
                    _ => {}
                }
            }
            if quote.is_none() {
                break;
            }
            self.tag.push(b'>');
        }
        self.element().map(Some)
    }

    /// The start or end tag in `self.tag`.
    fn element(&mut self) -> Result<Token, Stop> {
        let tag = std::mem::take(&mut self.tag);
        let result = self.element_of(&tag);
        self.tag = tag;
        result
    }

    fn element_of(&mut self, tag: &[u8]) -> Result<Token, Stop> {
        if let Some(name) = tag.strip_prefix(b"/") {
            if self.open.pop().as_deref() != Some(name.trim_ascii_end()) {
                return Err(Stop::Malformed("an end tag of an element that is not open"));
            }
            self.name = local(name.trim_ascii_end());
            return Ok(Token::End);
        }
        let (tag, empty) = match tag.strip_suffix(b"/") {
            Some(tag) => (tag, true),
            None => (tag, false),
        };
        let end = tag
            .iter()
            .position(u8::is_ascii_whitespace)
            .unwrap_or(tag.len());
        let (name, mut rest) = tag.split_at(end);
        if name.is_empty() {
            return Err(Stop::Malformed("a tag without a name"));
        }
        if self.open.is_empty() && self.begun {
            return Err(Stop::Malformed("a second root element"));
        }
        self.begun = true;
        self.attributes.clear();
        loop {
            rest = rest.trim_ascii_start();
            if rest.is_empty() {
                break;
            }
            const NO_VALUE: Stop = Stop::Malformed("an attribute without a quoted value");
            let equals = rest.iter().position(|&b| b == b'=').ok_or(NO_VALUE)?;
            let name = local(rest[..equals].trim_ascii());
            rest = rest[equals + 1..].trim_ascii_start();
            let quote = *rest
                .first()
                .filter(|b| matches!(b, b'"' | b'\''))
                .ok_or(NO_VALUE)?;
            let end = rest[1..].iter().position(|&b| b == quote).ok_or(NO_VALUE)?;
            if self.attributes.len() == MAX_FIELDS {
                return Err(too_many("attributes of an XML tag", MAX_FIELDS).into());
            }
            self.attributes.push((name, unescaped(&rest[1..=end])?));
            rest = &rest[end + 2..];
        }
        if self.open.len() == MAX_DEPTH {
            return Err(too_many("XML elements inside each other", MAX_DEPTH).into());
        }
        self.open.push(name.into());
        self.name = local(name);
        self.empty = empty;
        self.text.clear();
        Ok(Token::Start)
    }
}
