//! Valve's DMX files in their binary encoding 9, as Source 2 Viewer writes a decompiled animation clip
//! (`<!-- dmx encoding binary 9 format model 22 -->`): a string table, the elements' types and names, then each
//! element's attributes. Read for a clip's skeleton and channels ([`crate::viewmodel`]).

use std::collections::HashMap;

use anyhow::{Context as _, Result, bail, ensure};

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// Another element by its place in the file; none below zero.
    Element(i32),
    Int(i32),
    Float(f32),
    Bool(bool),
    Text(String),
    /// Seconds.
    Time(f32),
    Vector3([f32; 3]),
    /// x, y, z, w.
    Quaternion([f32; 4]),
    Array(Vec<Value>),
    /// A type nothing here reads.
    Other,
}

#[derive(Debug, Clone, Default)]
pub struct Element {
    pub kind: String,
    pub name: String,
    pub attributes: HashMap<String, Value>,
}

impl Element {
    pub fn element(&self, name: &str) -> Option<usize> {
        match self.attributes.get(name)? {
            Value::Element(i) if *i >= 0 => Some(*i as usize),
            _ => None,
        }
    }

    pub fn elements(&self, name: &str) -> Vec<usize> {
        match self.attributes.get(name) {
            Some(Value::Array(a)) => a.iter().filter_map(|v| if let Value::Element(i) = v { usize::try_from(*i).ok() } else { None }).collect(),
            _ => Vec::new(),
        }
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        if let Value::Text(s) = self.attributes.get(name)? { Some(s) } else { None }
    }

    pub fn float(&self, name: &str) -> Option<f32> {
        match self.attributes.get(name)? {
            Value::Float(f) | Value::Time(f) => Some(*f),
            Value::Int(i) => Some(*i as f32),
            _ => None,
        }
    }

    pub fn array(&self, name: &str) -> &[Value] {
        if let Some(Value::Array(a)) = self.attributes.get(name) { a } else { &[] }
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8]> {
        let slice = self.bytes.get(self.at..self.at + n).context("a DMX file cut short")?;
        self.at += n;
        Ok(slice)
    }

    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into()?))
    }

    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into()?))
    }

    fn floats<const N: usize>(&mut self) -> Result<[f32; N]> {
        let mut out = [0.0; N];
        for v in &mut out {
            *v = self.f32()?;
        }
        Ok(out)
    }

    fn text(&mut self) -> Result<String> {
        let end = self.bytes[self.at.min(self.bytes.len())..].iter().position(|&b| b == 0).context("a DMX string without its end")?;
        let s = String::from_utf8_lossy(&self.bytes[self.at..self.at + end]).into_owned();
        self.at += end + 1;
        Ok(s)
    }

    fn value(&mut self, kind: u8, strings: &[String], in_array: bool) -> Result<Value> {
        Ok(match kind {
            1 => match self.i32()? {
                -2 => {
                    self.text()?;
                    Value::Element(-1)
                }
                i => Value::Element(i),
            },
            2 => Value::Int(self.i32()?),
            3 => Value::Float(self.f32()?),
            4 => Value::Bool(self.take(1)?[0] != 0),
            5 if in_array => Value::Text(self.text()?),
            5 => Value::Text(strings.get(self.i32()? as usize).cloned().context("a DMX string outside its table")?),
            6 => {
                let n = self.i32()?;
                self.take(n.max(0) as usize)?;
                Value::Other
            }
            7 => Value::Time(self.i32()? as f32 / 10_000.0),
            8 | 16 => {
                self.take(if kind == 8 { 4 } else { 1 })?;
                Value::Other
            }
            9 => {
                self.take(8)?;
                Value::Other
            }
            10 | 12 => Value::Vector3(self.floats()?),
            11 => {
                self.take(16)?;
                Value::Other
            }
            13 => Value::Quaternion(self.floats()?),
            14 => {
                self.take(64)?;
                Value::Other
            }
            15 => {
                self.take(8)?;
                Value::Other
            }
            other => bail!("a DMX attribute of type {other}"),
        })
    }
}

/// A file's elements, the first its root.
pub fn parse(bytes: &[u8]) -> Result<Vec<Element>> {
    let line = bytes.iter().position(|&b| b == b'\n').context("a DMX file without its header")?;
    let header = String::from_utf8_lossy(&bytes[..line]);
    ensure!(header.contains("encoding binary 9"), "not a binary 9 DMX file: {header}");
    let mut r = Reader { bytes, at: line + 2 };
    ensure!(r.i32()? == 0, "a DMX file with prefix attributes");
    let strings: Vec<String> = (0..r.i32()?).map(|_| r.text()).collect::<Result<_>>()?;
    let string = |i: i32| strings.get(i as usize).cloned().context("a DMX string outside its table");
    let mut elements = Vec::new();
    for _ in 0..r.i32()? {
        let (kind, name) = (string(r.i32()?)?, string(r.i32()?)?);
        r.take(16)?;
        elements.push(Element { kind, name, attributes: HashMap::new() });
    }
    for element in &mut elements {
        for _ in 0..r.i32()? {
            let name = string(r.i32()?)?;
            let kind = r.take(1)?[0];
            let value = if kind > 32 { Value::Array((0..r.i32()?).map(|_| r.value(kind - 32, &strings, true)).collect::<Result<_>>()?) } else { r.value(kind, &strings, false)? };
            element.attributes.insert(name, value);
        }
    }
    Ok(elements)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_binary_dmx_reads_its_elements_and_their_attributes() {
        let mut b = b"<!-- dmx encoding binary 9 format model 22 -->\n\0".to_vec();
        let int = |b: &mut Vec<u8>, v: i32| b.extend(v.to_le_bytes());
        int(&mut b, 0);
        int(&mut b, 5);
        b.extend(b"root\0DmElement\0child\0at\0name\0");
        int(&mut b, 2);
        for name in [0, 4] {
            int(&mut b, 1);
            int(&mut b, name);
            b.extend([0; 16]);
        }
        // the root: an element, and an array of two vectors
        int(&mut b, 2);
        int(&mut b, 2);
        b.push(1);
        int(&mut b, 1);
        int(&mut b, 3);
        b.push(32 + 10);
        int(&mut b, 2);
        for v in [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0] {
            b.extend(v.to_le_bytes());
        }
        // the child: a time and a string
        int(&mut b, 2);
        int(&mut b, 3);
        b.push(7);
        int(&mut b, 5000);
        int(&mut b, 4);
        b.push(5);
        int(&mut b, 2);
        let e = parse(&b).unwrap();
        assert_eq!((e.len(), e[0].name.as_str(), e[0].element("child"), e[1].name.as_str()), (2, "root", Some(1), "name"));
        assert_eq!(e[0].array("at"), [Value::Vector3([1.0, 2.0, 3.0]), Value::Vector3([4.0, 5.0, 6.0])]);
        assert_eq!((e[1].float("at"), e[1].text("name")), (Some(0.5), Some("child")));
    }
}
