//! The keys of one track, packed in one of many ways, and the values between them.
use super::WIDE_TRACKS;
use crate::read::{ParseError, ParseResult, Reader};

/// Values over time: vectors of 3, or rotations as quaternions (X, Y, Z, W).
#[derive(Debug, Clone, PartialEq)]
pub struct Track<const N: usize> {
    /// The frame of each value, rising.
    pub frames: Vec<f32>,
    pub values: Vec<[f32; N]>,
}

/// Which parts of a value a key holds.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shape {
    All,
    One(usize),
    /// One number for all three.
    Uniform,
    Two(usize, usize),
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Packing {
    /// Bytes of a key.
    size: usize,
    shape: Shape,
    /// The key's bytes run from high to low.
    big: bool,
    /// The bits of each number, or `None` for plain floats.
    bits: Option<usize>,
}

impl Packing {
    /// `code` has the size in its high half and the shape in its low one.
    fn of(version: u32, code: u8, is_rotation: bool) -> Option<Self> {
        let size = match (version == WIDE_TRACKS, code >> 4) {
            (_, 0) if is_rotation => 16,
            (_, 0) => 12,
            (true, 2) => 2,
            (true, 3) => 4,
            (true, 5) => 6,
            (true, 7) => 8,
            (true, 11) => 12,
            (false, size @ (1..=8 | 12)) => size.into(),
            _ => return None,
        };
        let shape = match code & 0xf {
            0 => Shape::All,
            axis @ 1..=3 => Shape::One(usize::from(axis) - 1),
            4 if !is_rotation => Shape::Uniform,
            5 if !is_rotation => Shape::Two(0, 1),
            6 if !is_rotation => Shape::Two(1, 2),
            7 if !is_rotation => Shape::Two(2, 0),
            _ => return None,
        };
        let bits = match (shape, size) {
            (Shape::All, 12 | 16) | (Shape::One(_) | Shape::Uniform, 4) | (Shape::Two(..), 8) => None,
            (Shape::All, _) => Some(size * 8 / 3),
            (Shape::One(_) | Shape::Uniform, _) => Some(size * 8),
            (Shape::Two(..), _) => Some(size * 4),
        };
        // Packed numbers are taken out of 64 bits, each with fewer than those.
        if bits.is_some_and(|bits| size > 8 || bits >= 64) {
            return None;
        }
        let big = match size {
            3 => shape != Shape::All,
            5 | 7 => true,
            6 => version >= 932,
            _ => false,
        };
        Some(Self { size, shape, big, bits })
    }
}

impl<const N: usize> Track<N> {
    pub(super) fn read(file: &Reader<'_>, at: u64, version: u32) -> ParseResult<Self> {
        let mut r = file.fork_at(at)?;
        let kind = r.read_u32()?;
        let count = r.read_u32()? as usize;
        let [frames, values, parameters] = if version == WIDE_TRACKS {
            r.skip(8)?;
            [r.read_u64()?, r.read_u64()?, r.read_u64()?]
        } else {
            [r.read_u32()?.into(), r.read_u32()?.into(), r.read_u32()?.into()]
        };
        if count == 0 {
            return Err(ParseError::Unsupported("a track without keys"));
        }
        let frames = match (frames, (kind >> 20) & 0xf) {
            (0, _) if count == 1 => vec![0.],
            (0, _) => return Err(ParseError::Unsupported("a track without frames")),
            (at, 2) => file.fork_at(at)?.read_bytes(count)?.iter().map(|&frame| frame.into()).collect(),
            (at, 4) => file.fork_at(at)?.read_bytes(count * 2)?.as_chunks().0.iter().map(|&frame| u16::from_le_bytes(frame).into()).collect(),
            (at, 5) => file.fork_at(at)?.read_bytes(count * 4)?.as_chunks().0.iter().map(|&frame| u32::from_le_bytes(frame) as f32).collect(),
            _ => return Err(ParseError::Unsupported("a track's frames")),
        };
        let packing = Packing::of(version, (kind >> 12) as u8, N == 4).ok_or(ParseError::Unsupported("a track's packing"))?;
        // A packed vector of the oldest version, like every packed rotation, has its scales and offsets in fours.
        let stride = if N == 4 || version == WIDE_TRACKS { 4 } else { 3 };
        let given = match (packing.shape, packing.bits, N) {
            (Shape::All, None, _) | (Shape::Uniform, None, _) | (Shape::One(_), None, 4) => 0,
            (Shape::All, Some(_), _) => stride * 2,
            (Shape::Uniform, Some(_), _) | (Shape::One(_), Some(_), 4) => 2,
            (Shape::One(_), None, _) | (Shape::Two(..), None, _) => 3,
            (Shape::One(_), Some(_), _) => 4,
            (Shape::Two(..), Some(_), _) => 5,
        };
        let mut numbers = [0.; 8];
        if given > 0 {
            let mut r = file.fork_at(parameters)?;
            for number in &mut numbers[..given] {
                *number = r.read_f32()?;
            }
        }
        let keys = file.fork_at(values)?.read_bytes(count * packing.size)?;
        let values = keys.chunks_exact(packing.size).map(|key| unpack(key, packing, &numbers, stride)).collect();
        Ok(Self { frames, values })
    }

    /// The value at `frame`: the first or last one outside the keys.
    pub fn at(&self, frame: f32) -> [f32; N] {
        let next = self.frames.partition_point(|&key| key <= frame);
        if next == 0 || next == self.frames.len() {
            return self.values[next.saturating_sub(1)];
        }
        let [from, to] = [self.frames[next - 1], self.frames[next]];
        let part = (frame - from) / (to - from);
        let [from, to] = [self.values[next - 1], self.values[next]];
        // A quaternion and its opposite turn the same way: take the near one.
        let sign = if N == 4 && from.iter().zip(to).map(|(a, b)| a * b).sum::<f32>() < 0. { -1. } else { 1. };
        let mixed: [f32; N] = std::array::from_fn(|i| from[i] + (to[i] * sign - from[i]) * part);
        if N == 4 { normalized(mixed) } else { mixed }
    }
}

fn normalized<const N: usize>(value: [f32; N]) -> [f32; N] {
    let length = value.iter().map(|v| v * v).sum::<f32>().sqrt();
    value.map(|v| v / length)
}

/// One key as a value. `numbers` holds the scales, then the offsets.
fn unpack<const N: usize>(key: &[u8], packing: Packing, numbers: &[f32; 8], stride: usize) -> [f32; N] {
    let float = |i: usize| f32::from_le_bytes(std::array::from_fn(|byte| key[i * 4 + byte]));
    let mut value = [0.; N];
    if packing.shape == Shape::All && key.len() == N * 4 {
        return std::array::from_fn(float);
    }
    let word = |bytes: &mut dyn Iterator<Item = &u8>| bytes.fold(0u64, |word, &byte| word << 8 | u64::from(byte));
    let word = if packing.big { word(&mut key.iter()) } else if key.len() <= 8 { word(&mut key.iter().rev()) } else { 0 };
    // The key's number `i` between 0 and 1, or as it is.
    let number = |i: usize| match packing.bits {
        None => float(i),
        Some(bits) => ((word >> (bits * i)) & ((1 << bits) - 1)) as f32 / ((1u64 << bits) - 1) as f32,
    };
    let coded = packing.bits.is_some();
    match packing.shape {
        Shape::All => {
            for i in 0..3 {
                value[i] = if coded { number(i) * numbers[i] + numbers[stride + i] } else { number(i) };
            }
        }
        Shape::Uniform => value.fill(if coded { number(0) * numbers[0] + numbers[1] } else { number(0) }),
        // The other parts of a vector do not change: they are given with the offsets. Those of a rotation are 0.
        Shape::One(axis) if N == 4 => value[axis] = if coded { number(0) * numbers[0] + numbers[1] } else { number(0) },
        Shape::One(axis) => {
            let rest = &numbers[usize::from(coded)..];
            value[..3].copy_from_slice(&rest[..3]);
            value[axis] = if coded { number(0) * numbers[0] + rest[axis] } else { number(0) };
        }
        Shape::Two(a, b) => {
            let rest = &numbers[if coded { 2 } else { 0 }..];
            value[..3].copy_from_slice(&rest[..3]);
            for (i, axis) in [a, b].into_iter().enumerate() {
                value[axis] = if coded { number(i) * numbers[i] + rest[axis] } else { number(i) };
            }
        }
    }
    if N == 4 {
        // W is left out: the length is 1, and W not negative.
        value[3] = (1. - value[..3].iter().map(|v| v * v).sum::<f32>()).max(0.).sqrt();
        return normalized(value);
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unpacked<const N: usize>(version: u32, code: u8, key: &[u8], numbers: &[f32]) -> [f32; N] {
        let packing = Packing::of(version, code, N == 4).unwrap();
        assert_eq!(packing.size, key.len());
        let mut all = [0.; 8];
        all[..numbers.len()].copy_from_slice(numbers);
        unpack(key, packing, &all, if N == 4 || version == WIDE_TRACKS { 4 } else { 3 })
    }

    /// One of each way to pack, by the bit layouts of the games' own files.
    #[test]
    fn keys_unpack_by_size_shape_and_version() {
        let near = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3);
        let ten = ((1023u32) | 512 << 20).to_le_bytes();
        assert!(near(&unpacked::<3>(993, 0x40, &ten, &[2., 2., 2., 1., 5., -1.]), &[3., 5., 0.001]));
        assert!(near(&unpacked::<3>(65, 0x30, &ten, &[2., 2., 2., 0., 1., 5., -1., 0.]), &[3., 5., 0.001]));
        assert!(near(&unpacked::<3>(993, 0x22, &[0xff, 0xff], &[4., 1., 2., 3.]), &[1., 6., 3.]));
        assert!(near(&unpacked::<3>(993, 0x47, &[0xff, 0xff, 0, 0], &[4., 5., 1., 2., 3.]), &[1., 2., 7.]));
        // Three 13 bit numbers, the last in the high bits of the first byte.
        assert!(near(&unpacked::<4>(993, 0x50, &[0, 0, 0, 0x1f, 0xff], &[0.6, 1., 1., 0., 0., 0., 0., 0.]), &[0.6, 0., 0., 0.8]));
        assert!(near(&unpacked::<4>(993, 0x43, &0.6f32.to_le_bytes(), &[]), &[0., 0., 0.6, 0.8]));
        // The same bytes turned around between generations.
        assert!(near(&unpacked::<4>(603, 0x60, &[0xff, 0xff, 0, 0, 0, 0], &[0.6, 0.6, 0.6]), &[0.6, 0., 0., 0.8]));
        assert!(near(&unpacked::<4>(993, 0x60, &[0xff, 0xff, 0, 0, 0, 0], &[0.6, 0.6, 0.6]), &[0., 0., 0.6, 0.8]));
        assert_eq!(Packing::of(993, 0x24, true), None);
    }

    #[test]
    fn values_hold_outside_the_keys_and_rotations_take_the_short_way() {
        let track = Track { frames: vec![2., 4.], values: vec![[0., 0., 0.], [2., 4., 6.]] };
        assert_eq!([0., 3., 9.].map(|frame| track.at(frame)), [[0.; 3], [1., 2., 3.], [2., 4., 6.]]);
        let turn = Track { frames: vec![0., 2.], values: vec![[0., 0., 0., 1.], [0., 0., 0., -1.]] };
        assert_eq!(turn.at(1.), [0., 0., 0., 1.]);
    }
}
