//! One `<channel>` or `<programme>` element and its descendants, walked the way PHP's
//! `XMLReader` walks the `readOuterXml()` copy the editor parses each of them from.

use std::io::BufRead;

use quick_xml::Reader;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesStart, Event};

use crate::epg::xmltv::attribute;

#[derive(Debug)]
pub struct Element {
    pub name: String,
    /// Depth below the subtree's root (the root is 0), like `XMLReader::$depth`.
    pub depth: usize,
    attributes: Vec<(String, String)>,
    /// Every text and CDATA descendant, like `XMLReader::readString()`.
    pub text: String,
}

impl Element {
    /// `XMLReader::getAttribute()`: the decoded value, or `None` when absent.
    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// `XMLReader` nodes that matter to the editor's parsers. Self-closing elements have no
/// `End`, exactly as `XMLReader` reports no `END_ELEMENT` for them.
#[derive(Debug)]
pub enum Node {
    Start(usize),
    End(String),
}

#[derive(Debug)]
pub struct Subtree {
    pub elements: Vec<Element>,
    pub nodes: Vec<Node>,
}

impl Subtree {
    pub fn root(&self) -> &Element {
        &self.elements[0]
    }

    /// Reads the rest of an element whose start the caller just read. An empty (`<x/>`) root
    /// has no content to read.
    pub fn read<R: BufRead>(reader: &mut Reader<R>, start: &BytesStart<'_>, empty: bool) -> quick_xml::Result<Self> {
        let mut subtree = Subtree {
            elements: Vec::new(),
            nodes: Vec::new(),
        };
        let mut open: Vec<usize> = Vec::new();
        subtree.open(start, 0, empty, &mut open);
        if empty {
            return Ok(subtree);
        }

        let mut buf = Vec::new();
        while !open.is_empty() {
            match reader.read_event_into(&mut buf)? {
                Event::Start(element) => subtree.open(&element, open.len(), false, &mut open),
                Event::Empty(element) => subtree.open(&element, open.len(), true, &mut open),
                Event::End(_) => {
                    let index = open.pop().expect("an open element");
                    subtree.nodes.push(Node::End(subtree.elements[index].name.clone()));
                }
                Event::Text(text) => subtree.append_text(&open, &text.xml10_content()),
                Event::CData(text) => subtree.append_text(&open, &text),
                Event::GeneralRef(entity) => {
                    if let Some(ch) = entity.resolve_char_ref()? {
                        subtree.append_text(&open, ch.encode_utf8(&mut [0; 4]));
                    } else if let Some(value) = resolve_predefined_entity(&entity) {
                        subtree.append_text(&open, value);
                    }
                }
                Event::Eof => {
                    return Err(quick_xml::Error::Io(std::sync::Arc::new(
                        std::io::ErrorKind::UnexpectedEof.into(),
                    )));
                }
                _ => {}
            }
            buf.clear();
        }

        Ok(subtree)
    }

    fn open(&mut self, start: &BytesStart<'_>, depth: usize, empty: bool, open: &mut Vec<usize>) {
        let index = self.elements.len();
        self.elements.push(Element {
            name: start.name().as_ref().to_string(),
            depth,
            attributes: start
                .attributes()
                .with_checks(false)
                .flatten()
                .filter_map(|attr| {
                    let key = attr.key.as_ref().to_string();
                    attribute(start, &key).map(|value| (key, value))
                })
                .collect(),
            text: String::new(),
        });
        self.nodes.push(Node::Start(index));
        if !empty {
            open.push(index);
        }
    }

    fn append_text(&mut self, open: &[usize], text: &str) {
        for &index in open {
            self.elements[index].text.push_str(text);
        }
    }
}
