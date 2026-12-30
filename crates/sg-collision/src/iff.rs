use crate::CollisionError;

/// Parsed SWG IFF tree node.
///
/// SWG IFF containers use big-endian 4-byte tag + 4-byte size headers with exact (unpadded)
/// chunk byte lengths and little-endian inner payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IffNode {
    Form {
        form_type: [u8; 4],
        children: Vec<IffNode>,
    },
    Chunk {
        tag: [u8; 4],
        data: Vec<u8>,
    },
}

impl IffNode {
    /// Constructs a `FORM` container node.
    pub fn form(form_type: [u8; 4], children: Vec<IffNode>) -> Self {
        Self::Form {
            form_type,
            children,
        }
    }

    /// Constructs a leaf data chunk node.
    pub fn chunk(tag: [u8; 4], data: Vec<u8>) -> Self {
        Self::Chunk { tag, data }
    }

    /// Parses a complete single-root SWG IFF byte buffer.
    pub fn parse(bytes: &[u8]) -> Result<Self, CollisionError> {
        let (node, consumed) = Self::parse_at(bytes, 0)?;
        if consumed != bytes.len() {
            return Err(CollisionError::IffParse(format!(
                "trailing {} bytes after root IFF node",
                bytes.len() - consumed
            )));
        }
        Ok(node)
    }

    fn parse_at(bytes: &[u8], offset: usize) -> Result<(Self, usize), CollisionError> {
        if bytes.len().saturating_sub(offset) < 8 {
            return Err(CollisionError::IffParse(format!(
                "truncated IFF header at offset {offset}"
            )));
        }
        let tag: [u8; 4] = bytes[offset..offset + 4].try_into().unwrap();
        let size = u32::from_be_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let body_start = offset + 8;
        let body_end = body_start
            .checked_add(size)
            .ok_or_else(|| CollisionError::IffParse("IFF chunk size overflow".into()))?;
        if body_end > bytes.len() {
            return Err(CollisionError::IffParse(format!(
                "IFF node '{}' at offset {offset} declares {size} bytes, exceeding buffer length {}",
                tag_str(&tag),
                bytes.len()
            )));
        }

        if &tag == b"FORM" {
            if size < 4 {
                return Err(CollisionError::IffParse(format!(
                    "FORM at offset {offset} has size {size} < 4"
                )));
            }
            let form_type: [u8; 4] = bytes[body_start..body_start + 4].try_into().unwrap();
            let mut cursor = body_start + 4;
            let mut children = Vec::new();
            while cursor < body_end {
                let (child, next) = Self::parse_at(bytes, cursor)?;
                children.push(child);
                cursor = next;
            }
            if cursor != body_end {
                return Err(CollisionError::IffParse(format!(
                    "FORM '{}' child bounds mismatch at offset {cursor} != {body_end}",
                    tag_str(&form_type)
                )));
            }
            Ok((
                Self::Form {
                    form_type,
                    children,
                },
                body_end,
            ))
        } else {
            Ok((
                Self::Chunk {
                    tag,
                    data: bytes[body_start..body_end].to_vec(),
                },
                body_end,
            ))
        }
    }

    /// Encodes this IFF node and all descendants into SWG big-endian IFF wire bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            Self::Form {
                form_type,
                children,
            } => {
                let mut body = Vec::new();
                body.extend_from_slice(form_type);
                for child in children {
                    child.encode_into(&mut body);
                }
                let size = u32::try_from(body.len()).expect("IFF FORM size exceeds u32::MAX");
                out.extend_from_slice(b"FORM");
                out.extend_from_slice(&size.to_be_bytes());
                out.extend_from_slice(&body);
            }
            Self::Chunk { tag, data } => {
                let size = u32::try_from(data.len()).expect("IFF chunk size exceeds u32::MAX");
                out.extend_from_slice(tag);
                out.extend_from_slice(&size.to_be_bytes());
                out.extend_from_slice(data);
            }
        }
    }

    pub fn as_form(&self) -> Option<(&[u8; 4], &[IffNode])> {
        match self {
            Self::Form {
                form_type,
                children,
            } => Some((form_type, children)),
            Self::Chunk { .. } => None,
        }
    }

    pub fn as_chunk(&self) -> Option<(&[u8; 4], &[u8])> {
        match self {
            Self::Chunk { tag, data } => Some((tag, data)),
            Self::Form { .. } => None,
        }
    }

    /// Finds the first direct child `FORM` matching `target_type`.
    pub fn find_form(&self, target_type: &[u8; 4]) -> Option<&IffNode> {
        let (_, children) = self.as_form()?;
        children
            .iter()
            .find(|c| matches!(c, Self::Form { form_type, .. } if form_type == target_type))
    }

    /// Finds the first direct child `Chunk` matching `target_tag`.
    pub fn find_chunk(&self, target_tag: &[u8; 4]) -> Option<&[u8]> {
        let (_, children) = self.as_form()?;
        children.iter().find_map(|c| match c {
            Self::Chunk { tag, data } if tag == target_tag => Some(data.as_slice()),
            _ => None,
        })
    }

    /// Unwraps a version wrapper `FORM` (e.g. `0003`, `0004`, `0005`, `0006`) if this `FORM`
    /// contains a single numeric version child `FORM`, otherwise returns `self`.
    pub fn unwrap_version_form(&self) -> &IffNode {
        if let Some((_, children)) = self.as_form() {
            if children.len() == 1 {
                if let Some((ft, _)) = children[0].as_form() {
                    if ft.iter().all(|b| b.is_ascii_digit()) {
                        return &children[0];
                    }
                }
            }
        }
        self
    }
}

pub fn tag_str(tag: &[u8; 4]) -> String {
    String::from_utf8_lossy(tag).into_owned()
}

/// Little-endian cursor helper for reading SWG IFF chunk payloads.
pub struct LeCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> LeCursor<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], CollisionError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| CollisionError::IffParse("chunk read overflow".into()))?;
        if end > self.data.len() {
            return Err(CollisionError::IffParse(format!(
                "unexpected end of IFF chunk: needed {n} bytes at {}, only {} left",
                self.pos,
                self.remaining()
            )));
        }
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    pub fn read_u8(&mut self) -> Result<u8, CollisionError> {
        Ok(self.take(1)?[0])
    }

    pub fn read_u32(&mut self) -> Result<u32, CollisionError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn read_i32(&mut self) -> Result<i32, CollisionError> {
        let b = self.take(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn read_f32(&mut self) -> Result<f32, CollisionError> {
        let b = self.take(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Reads a null-terminated UTF-8 C string (or consumes remaining bytes if no trailing NUL).
    pub fn read_cstring(&mut self) -> Result<String, CollisionError> {
        let slice = &self.data[self.pos..];
        let (str_bytes, advance) = match slice.iter().position(|&b| b == 0) {
            Some(idx) => (&slice[..idx], idx + 1),
            None => (slice, slice.len()),
        };
        self.pos += advance;
        let s = std::str::from_utf8(str_bytes)
            .map_err(|e| CollisionError::IffParse(format!("invalid UTF-8 string in chunk: {e}")))?;
        Ok(s.to_string())
    }
}
