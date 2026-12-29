//! Points and matrices in PostScript's order of operands.

use crate::object::{Res, Signal};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Point {
    pub(crate) x: f64,
    pub(crate) y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Matrix(pub(crate) [f64; 6]);

/// Coordinates beyond this are errors, as in other interpreters.
const MAX_COORDINATE: f64 = 1e9;

impl Matrix {
    pub(crate) const IDENTITY: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    pub(crate) fn from_slice(numbers: &[f64]) -> Option<Self> {
        <[f64; 6]>::try_from(numbers).ok().map(Self)
    }

    /// The matrix that applies `self` first and then `next`.
    pub(crate) fn then(self, next: Self) -> Self {
        let [a, b, c, d, e, f] = self.0;
        let [g, h, i, j, k, l] = next.0;
        Self([
            a * g + b * i,
            a * h + b * j,
            c * g + d * i,
            c * h + d * j,
            e * g + f * i + k,
            e * h + f * j + l,
        ])
    }

    pub(crate) fn apply(self, x: f64, y: f64) -> Point {
        let [a, b, c, d, e, f] = self.0;
        Point {
            x: a * x + c * y + e,
            y: b * x + d * y + f,
        }
    }

    pub(crate) fn apply_vector(self, x: f64, y: f64) -> Point {
        let [a, b, c, d, ..] = self.0;
        Point {
            x: a * x + c * y,
            y: b * x + d * y,
        }
    }

    pub(crate) fn checked(self, x: f64, y: f64) -> Res<Point> {
        let point = self.apply(x, y);
        if point.x.abs() < MAX_COORDINATE && point.y.abs() < MAX_COORDINATE {
            Ok(point)
        } else {
            Err(Signal::Error("limitcheck"))
        }
    }

    pub(crate) fn determinant(self) -> f64 {
        let [a, b, c, d, ..] = self.0;
        a * d - b * c
    }

    pub(crate) fn inverse(self) -> Option<Self> {
        let [a, b, c, d, e, f] = self.0;
        let det = self.determinant();
        let inverse = [
            d / det,
            -b / det,
            -c / det,
            a / det,
            (c * f - d * e) / det,
            (b * e - a * f) / det,
        ];
        inverse
            .iter()
            .all(|v| v.is_finite())
            .then_some(Self(inverse))
    }

    /// How much lengths grow, if that is the same in all directions.
    pub(crate) fn uniform_scale(self) -> Option<f64> {
        let [a, b, c, d, ..] = self.0;
        let (first, second) = (a.hypot(b), c.hypot(d));
        let is_uniform = (first - second).abs() <= 1e-3 * first.max(second)
            && (a * c + b * d).abs() <= 1e-3 * first * second;
        is_uniform.then_some(first)
    }
}
