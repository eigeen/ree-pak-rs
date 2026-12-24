//! Where bones are: matrices, and their parts.
use crate::Bone;

/// A bone's place in its parent: translation, rotation as a quaternion, scale.
#[derive(Debug, Clone, Copy)]
pub struct Local {
    pub translation: [f64; 3],
    pub rotation: [f64; 4],
    pub scale: [f64; 3],
}

/// Column by column.
pub type Matrix = [f64; 16];

pub fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|i| (0..4).map(|k| a[k * 4 + i % 4] * b[i / 4 * 4 + k]).sum())
}

impl Local {
    pub fn matrix(&self) -> Matrix {
        let [x, y, z, w] = self.rotation;
        let axes = [
            [1. - 2. * (y * y + z * z), 2. * (x * y + w * z), 2. * (x * z - w * y)],
            [2. * (x * y - w * z), 1. - 2. * (x * x + z * z), 2. * (y * z + w * x)],
            [2. * (x * z + w * y), 2. * (y * z - w * x), 1. - 2. * (x * x + y * y)],
        ];
        std::array::from_fn(|i| match (i / 4, i % 4) {
            (3, 3) => 1.,
            (_, 3) => 0.,
            (3, row) => self.translation[row],
            (column, row) => axes[column][row] * self.scale[column],
        })
    }
}

/// A bone at rest, worked out from where the bones are in the model, which is what the weights go by: the file's own local places
/// are rounded apart from them.
pub fn local(bones: &[Bone], bone: usize) -> Local {
    let global = bones[bone].global.map(f64::from);
    let m = match bones[bone].parent {
        Some(parent) => multiply(&bones[parent].inverse.map(f64::from), &global),
        None => global,
    };
    let column = |c: usize| [m[c * 4], m[c * 4 + 1], m[c * 4 + 2]];
    let mut axes = [column(0), column(1), column(2)];
    let mut scale = axes.map(|[x, y, z]| (x * x + y * y + z * z).sqrt());
    let [a, b, c] = axes;
    let determinant = a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0]) + a[2] * (b[0] * c[1] - b[1] * c[0]);
    if determinant < 0. {
        scale[0] = -scale[0]; // A mirrored bone: a rotation cannot mirror, one negative scale can.
    }
    for (axis, scale) in axes.iter_mut().zip(scale) {
        *axis = axis.map(|v| if scale == 0. { 0. } else { v / scale });
    }
    Local { translation: column(3), rotation: quaternion(axes), scale }
}

/// X, Y, Z, W of the rotation with these axes.
fn quaternion([x, y, z]: [[f64; 3]; 3]) -> [f64; 4] {
    // Each component's square, from the diagonal; the largest is safe to divide by.
    let squares = [1. + x[0] - y[1] - z[2], 1. - x[0] + y[1] - z[2], 1. - x[0] - y[1] + z[2], 1. + x[0] + y[1] + z[2]];
    let largest = (0..4).max_by(|&a, &b| squares[a].total_cmp(&squares[b])).unwrap();
    let [xy, xz, yz] = [x[1] + y[0], x[2] + z[0], y[2] + z[1]];
    let [wx, wy, wz] = [y[2] - z[1], z[0] - x[2], x[1] - y[0]];
    let s = squares[largest];
    let q = match largest {
        0 => [s, xy, xz, wx],
        1 => [xy, s, yz, wy],
        2 => [xz, yz, s, wz],
        _ => [wx, wy, wz, s],
    };
    let length = q.iter().map(|v| v * v).sum::<f64>().sqrt();
    q.map(|v| v / length)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rotations by every axis past a half turn, where each branch of the conversion is the one taken.
    #[test]
    fn a_bone_is_placed_in_its_parent() {
        let turns: [(Matrix, [f64; 4]); 3] = [
            ([1., 0., 0., 0., 0., -1., 0., 0., 0., 0., -1., 0., 0., 0., 0., 1.], [1., 0., 0., 0.]),
            ([0., 1., 0., 0., -1., 0., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.], [0., 0., 0.5f64.sqrt(), 0.5f64.sqrt()]),
            ([-1., 0., 0., 0., 0., 1., 0., 0., 0., 0., -1., 0., 0., 0., 0., 1.], [0., 1., 0., 0.]),
        ];
        for (turn, expected) in turns {
            let parent = [2., 0., 0., 0., 0., 2., 0., 0., 0., 0., 2., 0., 1., 2., 3., 1.];
            let inverse = [0.5, 0., 0., 0., 0., 0.5, 0., 0., 0., 0., 0.5, 0., -0.5, -1., -1.5, 1.];
            let mut placed = turn;
            placed[12..15].copy_from_slice(&[4., 5., 6.]);
            let child = multiply(&parent, &placed);
            let bone = |parent, global: Matrix, inverse: Matrix| Bone {
                name: String::new(),
                parent,
                global: global.map(|v| v as f32),
                inverse: inverse.map(|v| v as f32),
            };
            let found = local(&[bone(None, parent, inverse), bone(Some(0), child, [0.; 16])], 1);
            assert_eq!((found.translation, found.scale), ([4., 5., 6.], [1.; 3]));
            let same: f64 = found.rotation.iter().zip(expected).map(|(a, b)| a * b).sum();
            assert!((same.abs() - 1.).abs() < 1e-9, "{:?} is not {expected:?}", found.rotation);
            assert!(found.matrix().iter().zip(placed).all(|(a, b)| (a - b).abs() < 1e-6));
        }
    }
}
