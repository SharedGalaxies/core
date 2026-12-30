use std::fs;
use std::path::Path;

use bytes::{BufMut, BytesMut};

use crate::{
    Aabb, CellMesh, CollisionError, CollisionWorld, FloorTriangle, PortalEdge, SceneMetadata,
    SpawnPoint, Vec3, WallSegment,
};

/// 4-byte file signature for compiled Shared Galaxies collision artifacts (`.sgcol`).
pub const SGCOL_MAGIC: &[u8; 4] = b"SGCL";

/// Current binary format version for `.sgcol` artifacts.
pub const SGCOL_VERSION: u16 = 1;

const HEADER_LEN: usize = 4 + 2 + 4 + 4; // magic + version + payload_len + crc32

impl CollisionWorld {
    /// Encodes this collision world into the versioned, checksummed `.sgcol` binary format.
    pub fn to_bytes(&self) -> Result<Vec<u8>, CollisionError> {
        let mut payload = BytesMut::with_capacity(4096);

        // Scene metadata
        write_str(&mut payload, &self.metadata.scene_id)?;
        write_f32(&mut payload, self.metadata.max_walk_speed);
        write_f32(&mut payload, self.metadata.max_run_speed);
        write_f32(&mut payload, self.metadata.step_height);

        // Cells
        write_len(&mut payload, self.cells.len(), "cells")?;
        for cell in &self.cells {
            payload.put_u32_le(cell.cell_id);
            write_str(&mut payload, &cell.name)?;
            write_vec3(&mut payload, cell.bounds.min);
            write_vec3(&mut payload, cell.bounds.max);

            write_len(&mut payload, cell.triangles.len(), "triangles")?;
            for tri in &cell.triangles {
                write_vec3(&mut payload, tri.v0);
                write_vec3(&mut payload, tri.v1);
                write_vec3(&mut payload, tri.v2);
                for n in tri.neighbors {
                    payload.put_i32_le(n);
                }
                for p in tri.portal_ids {
                    payload.put_i32_le(p);
                }
            }

            write_len(&mut payload, cell.wall_segments.len(), "wall_segments")?;
            for seg in &cell.wall_segments {
                write_vec3(&mut payload, seg.start);
                write_vec3(&mut payload, seg.end);
            }

            write_len(&mut payload, cell.portals.len(), "portals")?;
            for portal in &cell.portals {
                payload.put_u32_le(portal.portal_id);
                payload.put_u32_le(portal.target_cell_id);
                write_vec3(&mut payload, portal.start);
                write_vec3(&mut payload, portal.end);
                write_len(&mut payload, portal.polygon.len(), "portal polygon")?;
                for &v in &portal.polygon {
                    write_vec3(&mut payload, v);
                }
            }
        }

        // Spawn points
        write_len(&mut payload, self.spawns.len(), "spawns")?;
        for spawn in &self.spawns {
            write_str(&mut payload, &spawn.name)?;
            payload.put_u32_le(spawn.cell_id);
            write_vec3(&mut payload, spawn.pos);
            write_f32(&mut payload, spawn.yaw);
        }

        let payload_len = u32::try_from(payload.len())
            .map_err(|_| CollisionError::MalformedPayload("payload exceeds u32::MAX".into()))?;
        let crc = crc32fast::hash(&payload);

        let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
        out.extend_from_slice(SGCOL_MAGIC);
        out.extend_from_slice(&SGCOL_VERSION.to_le_bytes());
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// Decodes and verifies a `.sgcol` binary artifact (magic, version, length, and CRC32).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CollisionError> {
        if bytes.len() < HEADER_LEN {
            return Err(CollisionError::TruncatedData(format!(
                "expected at least {HEADER_LEN} header bytes, got {}",
                bytes.len()
            )));
        }

        if &bytes[0..4] != SGCOL_MAGIC {
            return Err(CollisionError::InvalidMagic);
        }

        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if version != SGCOL_VERSION {
            return Err(CollisionError::UnsupportedVersion(version));
        }

        let payload_len = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]) as usize;
        let expected_crc = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]);

        let expected_total = HEADER_LEN
            .checked_add(payload_len)
            .ok_or_else(|| CollisionError::MalformedPayload("payload length overflow".into()))?;
        if bytes.len() < expected_total {
            return Err(CollisionError::TruncatedData(format!(
                "expected {expected_total} bytes, got {}",
                bytes.len()
            )));
        }
        if bytes.len() > expected_total {
            return Err(CollisionError::TrailingBytes(bytes.len() - expected_total));
        }

        let payload = &bytes[HEADER_LEN..expected_total];
        let actual_crc = crc32fast::hash(payload);
        if actual_crc != expected_crc {
            return Err(CollisionError::ChecksumMismatch {
                expected: expected_crc,
                actual: actual_crc,
            });
        }

        let mut reader = PayloadReader::new(payload);
        let scene_id = reader.read_str()?;
        let max_walk_speed = reader.read_f32()?;
        let max_run_speed = reader.read_f32()?;
        let step_height = reader.read_f32()?;
        let metadata = SceneMetadata {
            scene_id,
            max_walk_speed,
            max_run_speed,
            step_height,
        };

        let cell_count = reader.read_u32()? as usize;
        let mut cells = Vec::with_capacity(cell_count.min(reader.remaining()));
        for _ in 0..cell_count {
            let cell_id = reader.read_u32()?;
            let name = reader.read_str()?;
            let min = reader.read_vec3()?;
            let max = reader.read_vec3()?;
            let bounds = Aabb { min, max };

            let tri_count = reader.read_u32()? as usize;
            let mut triangles = Vec::with_capacity(tri_count.min(reader.remaining() / 60));
            for _ in 0..tri_count {
                let v0 = reader.read_vec3()?;
                let v1 = reader.read_vec3()?;
                let v2 = reader.read_vec3()?;
                let neighbors = [reader.read_i32()?, reader.read_i32()?, reader.read_i32()?];
                let portal_ids = [reader.read_i32()?, reader.read_i32()?, reader.read_i32()?];
                triangles.push(FloorTriangle {
                    v0,
                    v1,
                    v2,
                    neighbors,
                    portal_ids,
                });
            }

            let wall_count = reader.read_u32()? as usize;
            let mut wall_segments = Vec::with_capacity(wall_count.min(reader.remaining() / 24));
            for _ in 0..wall_count {
                let start = reader.read_vec3()?;
                let end = reader.read_vec3()?;
                wall_segments.push(WallSegment { start, end });
            }

            let portal_count = reader.read_u32()? as usize;
            let mut portals = Vec::with_capacity(portal_count.min(reader.remaining() / 36));
            for _ in 0..portal_count {
                let portal_id = reader.read_u32()?;
                let target_cell_id = reader.read_u32()?;
                let start = reader.read_vec3()?;
                let end = reader.read_vec3()?;
                let poly_len = reader.read_u32()? as usize;
                let mut polygon = Vec::with_capacity(poly_len.min(reader.remaining() / 12));
                for _ in 0..poly_len {
                    polygon.push(reader.read_vec3()?);
                }
                portals.push(PortalEdge {
                    portal_id,
                    target_cell_id,
                    start,
                    end,
                    polygon,
                });
            }

            cells.push(CellMesh {
                cell_id,
                name,
                triangles,
                wall_segments,
                portals,
                bounds,
            });
        }

        let spawn_count = reader.read_u32()? as usize;
        let mut spawns = Vec::with_capacity(spawn_count.min(reader.remaining() / 20));
        for _ in 0..spawn_count {
            let name = reader.read_str()?;
            let cell_id = reader.read_u32()?;
            let pos = reader.read_vec3()?;
            let yaw = reader.read_f32()?;
            spawns.push(SpawnPoint {
                name,
                cell_id,
                pos,
                yaw,
            });
        }

        if reader.remaining() != 0 {
            return Err(CollisionError::MalformedPayload(format!(
                "unconsumed {} trailing bytes inside payload",
                reader.remaining()
            )));
        }

        Ok(Self {
            metadata,
            cells,
            spawns,
        })
    }

    /// Serializes this collision world as pretty-printed JSON for inspection and debugging.
    pub fn to_json_pretty(&self) -> Result<String, CollisionError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Deserializes a collision world from a JSON debug dump.
    pub fn from_json(json: &str) -> Result<Self, CollisionError> {
        Ok(serde_json::from_str(json)?)
    }

    /// Writes the encoded `.sgcol` binary artifact to disk.
    pub fn save_to_file(&self, path: impl AsRef<Path>) -> Result<(), CollisionError> {
        let bytes = self.to_bytes()?;
        if let Some(parent) = path.as_ref().parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::write(path, bytes)?;
        Ok(())
    }

    /// Reads and verifies a `.sgcol` binary artifact from disk.
    pub fn load_from_file(path: impl AsRef<Path>) -> Result<Self, CollisionError> {
        let bytes = fs::read(path)?;
        Self::from_bytes(&bytes)
    }
}

#[inline]
fn normalize_f32(v: f32) -> f32 {
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

fn write_f32(buf: &mut BytesMut, v: f32) {
    buf.put_f32_le(normalize_f32(v));
}

fn write_vec3(buf: &mut BytesMut, v: Vec3) {
    write_f32(buf, v.x);
    write_f32(buf, v.y);
    write_f32(buf, v.z);
}

fn write_len(buf: &mut BytesMut, len: usize, label: &str) -> Result<(), CollisionError> {
    let n = u32::try_from(len)
        .map_err(|_| CollisionError::MalformedPayload(format!("{label} count exceeds u32::MAX")))?;
    buf.put_u32_le(n);
    Ok(())
}

fn write_str(buf: &mut BytesMut, s: &str) -> Result<(), CollisionError> {
    let bytes = s.as_bytes();
    write_len(buf, bytes.len(), "string")?;
    buf.put_slice(bytes);
    Ok(())
}

struct PayloadReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> PayloadReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], CollisionError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| CollisionError::TruncatedData("offset overflow".into()))?;
        if end > self.data.len() {
            return Err(CollisionError::TruncatedData(format!(
                "needed {n} bytes at offset {}, only {} left",
                self.pos,
                self.remaining()
            )));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u32(&mut self) -> Result<u32, CollisionError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32(&mut self) -> Result<i32, CollisionError> {
        let b = self.take(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_f32(&mut self) -> Result<f32, CollisionError> {
        let b = self.take(4)?;
        let val = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        if !val.is_finite() {
            return Err(CollisionError::MalformedPayload(
                "non-finite float in .sgcol payload".into(),
            ));
        }
        Ok(val)
    }

    fn read_vec3(&mut self) -> Result<Vec3, CollisionError> {
        Ok(Vec3::new(
            self.read_f32()?,
            self.read_f32()?,
            self.read_f32()?,
        ))
    }

    fn read_str(&mut self) -> Result<String, CollisionError> {
        let len = self.read_u32()? as usize;
        let bytes = self.take(len)?;
        let s = std::str::from_utf8(bytes)
            .map_err(|e| CollisionError::MalformedPayload(format!("invalid UTF-8 string: {e}")))?;
        Ok(s.to_string())
    }
}
