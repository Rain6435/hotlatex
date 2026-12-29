//! The graphics state and paths.

use std::rc::Rc;

use crate::budget::{Charge, work};
use crate::matrix::{Matrix, Point};
use crate::object::{Dict, Object, Res, Signal};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Segment {
    Move(Point),
    Line(Point),
    Curve(Point, Point, Point),
    Close,
}

/// Clips that apply together, the last one first.
#[derive(Debug)]
pub(crate) struct Clip {
    pub(crate) path: Vec<Segment>,
    pub(crate) even_odd: bool,
    pub(crate) outer: Option<Rc<Self>>,
    pub(crate) depth: usize,
    /// Whether there is nothing inside.
    pub(crate) is_empty: bool,
    /// The box around what all of them leave: left, bottom, right and top.
    pub(crate) area: [f64; 4],
    pub(crate) _charge: Charge,
}

/// A colour that PDF knows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Color {
    Gray(f64),
    Rgb([f64; 3]),
    Cmyk([f64; 4]),
}

#[derive(Clone)]
pub(crate) enum Space {
    Gray,
    Rgb,
    Cmyk,
    /// `CIEBasedABC` with Lab-like components.
    Lab {
        ranges: [f64; 4],
    },
    Indexed {
        base: Rc<Self>,
        high: usize,
        table: Table,
    },
    /// Spot colours, with the procedure that gives the colour in the other space.
    Tint {
        count: usize,
        other: Rc<Self>,
        convert: Object,
    },
    Pattern(Option<Rc<Self>>),
}

#[derive(Clone)]
pub(crate) enum Table {
    Bytes(Rc<[u8]>),
    Procedure(Object),
}

impl Space {
    pub(crate) fn components(&self) -> usize {
        match self {
            Self::Gray | Self::Indexed { .. } => 1,
            Self::Rgb | Self::Lab { .. } => 3,
            Self::Cmyk => 4,
            Self::Tint { count, .. } => *count,
            Self::Pattern(base) => base.as_ref().map_or(0, |base| base.components()),
        }
    }

    /// Bytes of its tables.
    fn size(&self) -> usize {
        match self {
            Self::Indexed {
                base,
                table: Table::Bytes(bytes),
                ..
            } => bytes.len() + base.size(),
            Self::Indexed { base, .. } | Self::Pattern(Some(base)) => base.size(),
            Self::Tint { other, .. } => other.size(),
            _ => 0,
        }
    }

    /// Takes out the values of the program that it has.
    pub(crate) fn into_objects(self, objects: &mut Vec<Object>) {
        let mut next = Some(self);
        while let Some(space) = next {
            let inner = match space {
                Self::Indexed { base, table, .. } => {
                    if let Table::Procedure(procedure) = table {
                        objects.push(procedure);
                    }
                    Some(base)
                }
                Self::Tint { other, convert, .. } => {
                    objects.push(convert);
                    Some(other)
                }
                Self::Pattern(base) => base,
                _ => None,
            };
            next = inner.and_then(|inner| Rc::try_unwrap(inner).ok());
        }
    }
}

/// What paint consists of.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Paint {
    Color(Color),
    /// Number of a pattern in the output.
    Pattern(usize),
}

#[derive(Clone)]
pub(crate) struct GState {
    pub(crate) ctm: Matrix,
    pub(crate) path: Vec<Segment>,
    pub(crate) current: Option<Point>,
    pub(crate) start: Point,
    pub(crate) clip: Option<Rc<Clip>>,
    /// What `cliprestore` brings back.
    pub(crate) clips: Vec<Option<Rc<Clip>>>,
    pub(crate) space: Space,
    /// The colour space as the program gave it.
    pub(crate) space_object: Object,
    pub(crate) components: Vec<f64>,
    pub(crate) pattern: Option<Dict>,
    pub(crate) paint: Paint,
    pub(crate) line_width: f64,
    pub(crate) cap: i64,
    pub(crate) join: i64,
    pub(crate) miter: f64,
    pub(crate) dash: Rc<[f64]>,
    pub(crate) dash_phase: f64,
    pub(crate) flatness: f64,
    pub(crate) font: Option<Dict>,
    /// Set by `strokepath`: the path stands for the outline of its stroke.
    pub(crate) is_outline: bool,
    /// What `settransfer` changes in each colour.
    pub(crate) transfer: Option<Rc<Transfer>>,
    /// Set by `nulldevice`: nothing is drawn.
    pub(crate) has_no_device: bool,
    charge: Charge,
}

/// The functions that a program has for red, green, blue and gray.
pub(crate) struct Transfer {
    pub(crate) procedures: [Object; 4],
    /// Their results for 256 values, or `None` if they change nothing.
    pub(crate) tables: Option<[Vec<f64>; 4]>,
}

impl Transfer {
    /// Applies the function of one component.
    pub(crate) fn apply(table: &[f64], value: f64) -> f64 {
        let at = value.clamp(0.0, 1.0) * 255.0;
        let get = |at: f64| table.get(at as usize).copied().unwrap_or(value);
        let (low, high) = (get(at.floor()), get(at.ceil()));
        low + (high - low) * at.fract()
    }

    pub(crate) fn color(&self, color: Color) -> Color {
        let Some([red, green, blue, gray]) = &self.tables else {
            return color;
        };
        match color {
            Color::Gray(level) => Color::Gray(Self::apply(gray, level)),
            Color::Rgb([r, g, b]) => Color::Rgb([
                Self::apply(red, r),
                Self::apply(green, g),
                Self::apply(blue, b),
            ]),
            // The functions are about light, not about ink.
            Color::Cmyk([c, m, y, k]) => Color::Cmyk([
                1.0 - Self::apply(red, 1.0 - c),
                1.0 - Self::apply(green, 1.0 - m),
                1.0 - Self::apply(blue, 1.0 - y),
                1.0 - Self::apply(gray, 1.0 - k),
            ]),
        }
    }
}

const NO_POINT: Signal = Signal::Error("nocurrentpoint");

impl GState {
    pub(crate) fn new(space_object: Object) -> Self {
        Self {
            ctm: Matrix::IDENTITY,
            path: Vec::new(),
            current: None,
            start: Point { x: 0.0, y: 0.0 },
            clip: None,
            clips: Vec::new(),
            space: Space::Gray,
            space_object,
            components: vec![0.0],
            pattern: None,
            paint: Paint::Color(Color::Gray(0.0)),
            line_width: 1.0,
            cap: 0,
            join: 0,
            miter: 10.0,
            dash: Rc::from([]),
            dash_phase: 0.0,
            flatness: 1.0,
            font: None,
            is_outline: false,
            has_no_device: false,
            transfer: None,
            charge: Charge::default(),
        }
    }

    /// A copy whose memory counts.
    pub(crate) fn copy(&self) -> Self {
        let copy = self.clone();
        copy.charge.set(
            self.path.len() * size_of::<Segment>()
                + self.clips.len() * size_of::<Option<Rc<Clip>>>()
                + self.components.len() * size_of::<f64>()
                + self.space.size()
                + size_of::<Self>(),
        );
        copy
    }

    /// The paint after the transfer functions.
    pub(crate) fn final_paint(&self) -> Paint {
        match (&self.paint, &self.transfer) {
            (Paint::Color(color), Some(transfer)) => Paint::Color(transfer.color(*color)),
            (paint, _) => paint.clone(),
        }
    }

    pub(crate) fn new_path(&mut self) {
        self.path.clear();
        self.current = None;
        self.is_outline = false;
    }

    pub(crate) fn current(&self) -> Res<Point> {
        self.current.ok_or(NO_POINT)
    }

    /// The current point in the coordinates of the program.
    pub(crate) fn user_point(&self) -> Res<Point> {
        let point = self.current()?;
        let inverse = self.ctm.inverse();
        let inverse = inverse.ok_or(Signal::Error("undefinedresult"))?;
        Ok(inverse.apply(point.x, point.y))
    }

    pub(crate) fn move_to(&mut self, point: Point) {
        if let Some(Segment::Move(last)) = self.path.last_mut() {
            *last = point;
        } else {
            self.path.push(Segment::Move(point));
        }
        self.start = point;
        self.current = Some(point);
    }

    fn begin_segment(&mut self) -> Res {
        let current = self.current()?;
        // After `closepath`, the next part begins where the last one did.
        if matches!(self.path.last(), None | Some(Segment::Close)) {
            self.path.push(Segment::Move(current));
        }
        Ok(())
    }

    pub(crate) fn line_to(&mut self, point: Point) -> Res {
        self.begin_segment()?;
        self.path.push(Segment::Line(point));
        self.current = Some(point);
        Ok(())
    }

    pub(crate) fn curve_to(&mut self, a: Point, b: Point, c: Point) -> Res {
        self.begin_segment()?;
        self.path.push(Segment::Curve(a, b, c));
        self.current = Some(c);
        Ok(())
    }

    pub(crate) fn close_path(&mut self) {
        if self.current.is_some() && !matches!(self.path.last(), None | Some(Segment::Close)) {
            self.path.push(Segment::Close);
            self.current = Some(self.start);
        }
    }

    /// Adds a circular arc in the coordinates of the program.
    pub(crate) fn arc(&mut self, [x, y, radius, from, to]: [f64; 5], clockwise: bool) -> Res {
        if !(from.abs() < 1e7 && to.abs() < 1e7) {
            return Err(Signal::Error("limitcheck"));
        }
        let mut to = to;
        if clockwise {
            while to > from {
                to -= 360.0 * ((to - from) / 360.0).ceil();
            }
        } else {
            while to < from {
                to += 360.0 * ((from - to) / 360.0).ceil();
            }
        }
        let sweep = (to - from).clamp(-7200.0, 7200.0).to_radians();
        let count = (sweep.abs() / std::f64::consts::FRAC_PI_2 - 1e-9)
            .ceil()
            .max(1.0);
        let step = sweep / count;
        let length = 4.0 / 3.0 * (step / 4.0).tan() * radius;
        let from = from.to_radians();
        let at = |angle: f64| (x + radius * angle.cos(), y + radius * angle.sin());
        let first = at(from);
        let first = self.ctm.checked(first.0, first.1)?;
        if self.current.is_some() {
            self.line_to(first)?;
        } else {
            self.move_to(first);
        }
        if sweep == 0.0 {
            return Ok(());
        }
        for index in 0..count as usize {
            let start = from + step * index as f64;
            let end = start + step;
            let ((x0, y0), (x3, y3)) = (at(start), at(end));
            let ctm = self.ctm;
            self.curve_to(
                ctm.checked(x0 - length * start.sin(), y0 + length * start.cos())?,
                ctm.checked(x3 + length * end.sin(), y3 - length * end.cos())?,
                ctm.checked(x3, y3)?,
            )?;
        }
        Ok(())
    }

    /// Adds an arc between two tangents, and returns the points where it touches them.
    pub(crate) fn arc_to(&mut self, [x1, y1, x2, y2, radius]: [f64; 5]) -> Res<[f64; 4]> {
        let Point { x: x0, y: y0 } = self.user_point()?;
        let (ax, ay, bx, by) = (x0 - x1, y0 - y1, x2 - x1, y2 - y1);
        let (a, b) = (ax.hypot(ay), bx.hypot(by));
        let cross = ax * by - ay * bx;
        if a == 0.0 || b == 0.0 || (cross / (a * b)).abs() < 1e-9 {
            let corner = self.ctm.checked(x1, y1)?;
            self.line_to(corner)?;
            return Ok([x1, y1, x1, y1]);
        }
        let half = (cross.abs().atan2(ax * bx + ay * by)) / 2.0;
        let distance = radius / half.tan();
        let (sx, sy) = (x1 + ax / a * distance, y1 + ay / a * distance);
        let (ex, ey) = (x1 + bx / b * distance, y1 + by / b * distance);
        let to_center = radius / half.sin();
        let (mx, my) = (ax / a + bx / b, ay / a + by / b);
        let middle = mx.hypot(my);
        let (cx, cy) = (x1 + mx / middle * to_center, y1 + my / middle * to_center);
        let from = (sy - cy).atan2(sx - cx).to_degrees();
        let to = (ey - cy).atan2(ex - cx).to_degrees();
        self.arc([cx, cy, radius, from, to], cross > 0.0)?;
        Ok([sx, sy, ex, ey])
    }
}

/// Left, bottom, right and top of the points in `path`.
pub(crate) fn bounds(path: &[Segment]) -> Option<[f64; 4]> {
    work(path.len() / 8);
    let mut area: Option<[f64; 4]> = None;
    let mut add = |point: &Point| {
        let [l, b, r, t] = area.unwrap_or([point.x, point.y, point.x, point.y]);
        area = Some([
            l.min(point.x),
            b.min(point.y),
            r.max(point.x),
            t.max(point.y),
        ]);
    };
    for segment in path {
        match segment {
            Segment::Move(point) | Segment::Line(point) => add(point),
            Segment::Curve(a, b, c) => [a, b, c].into_iter().for_each(&mut add),
            Segment::Close => {}
        }
    }
    area
}

/// Replaces curves by lines.
pub(crate) fn flatten(path: &[Segment]) -> Vec<Segment> {
    const STEPS: u32 = 16;
    let mut flat = Vec::with_capacity(path.len());
    let mut last = Point { x: 0.0, y: 0.0 };
    for segment in path {
        match *segment {
            Segment::Curve(a, b, c) => {
                for step in 1..=STEPS {
                    let t = f64::from(step) / f64::from(STEPS);
                    let s = 1.0 - t;
                    let at = |p0: f64, p1: f64, p2: f64, p3: f64| {
                        s * s * s * p0
                            + 3.0 * s * s * t * p1
                            + 3.0 * s * t * t * p2
                            + t * t * t * p3
                    };
                    flat.push(Segment::Line(Point {
                        x: at(last.x, a.x, b.x, c.x),
                        y: at(last.y, a.y, b.y, c.y),
                    }));
                }
                last = c;
            }
            Segment::Move(point) | Segment::Line(point) => {
                last = point;
                flat.push(*segment);
            }
            Segment::Close => flat.push(*segment),
        }
    }
    flat
}

/// Lets each part of the path run the other way.
pub(crate) fn reverse(path: &[Segment]) -> Vec<Segment> {
    let mut result = Vec::with_capacity(path.len());
    let mut part: Vec<Segment> = Vec::new();
    let mut finish = |part: &mut Vec<Segment>| {
        let end = |segment: &Segment| match *segment {
            Segment::Move(point) | Segment::Line(point) | Segment::Curve(_, _, point) => {
                Some(point)
            }
            Segment::Close => None,
        };
        let is_closed = matches!(part.last(), Some(Segment::Close));
        let ends: Vec<Point> = part.iter().filter_map(end).collect();
        result.extend(ends.last().copied().map(Segment::Move));
        for index in (1..ends.len()).rev() {
            let to = ends[index - 1];
            result.push(match part[index] {
                Segment::Curve(a, b, _) => Segment::Curve(b, a, to),
                _ => Segment::Line(to),
            });
        }
        if is_closed {
            result.push(Segment::Close);
        }
        part.clear();
    };
    for segment in path {
        if matches!(segment, Segment::Move(_)) {
            finish(&mut part);
        }
        part.push(*segment);
    }
    finish(&mut part);
    result
}
