//! Outlines of Type 1 glyphs.

use crate::graphics::Segment;
use crate::matrix::Point;

const MAX_DEPTH: usize = 12;
const MAX_STEPS: usize = 100_000;

/// Where a glyph gets other parts of its font from.
pub(crate) trait Parts {
    /// Subroutine `index`, decrypted.
    fn subroutine(&self, index: usize) -> Option<Vec<u8>>;
    /// Program of the character that StandardEncoding has at `code`, decrypted.
    fn standard_glyph(&self, code: u8) -> Option<Vec<u8>>;
}

#[derive(Debug, Default)]
pub(crate) struct Outline {
    pub(crate) path: Vec<Segment>,
    pub(crate) width: (f64, f64),
}

struct Machine<'a> {
    parts: &'a dyn Parts,
    outline: Outline,
    stack: Vec<f64>,
    /// Results of `callothersubr` for `pop`.
    results: Vec<f64>,
    x: f64,
    y: f64,
    side: (f64, f64),
    /// Points of a flex, while one is collected.
    flex: Option<Vec<Point>>,
    is_open: bool,
    steps: usize,
}

/// Runs the decrypted `program`. Damaged programs give the part of the outline before the damage.
pub(crate) fn outline(program: &[u8], parts: &dyn Parts) -> Outline {
    let mut machine = Machine {
        parts,
        outline: Outline::default(),
        stack: Vec::new(),
        results: Vec::new(),
        x: 0.0,
        y: 0.0,
        side: (0.0, 0.0),
        flex: None,
        is_open: false,
        steps: 0,
    };
    machine.run(program, 0);
    machine.close();
    machine.outline
}

impl Machine<'_> {
    fn point(&self) -> Point {
        Point {
            x: self.x,
            y: self.y,
        }
    }

    fn close(&mut self) {
        if self.is_open {
            self.outline.path.push(Segment::Close);
            self.is_open = false;
        }
    }

    fn move_by(&mut self, x: f64, y: f64) {
        self.x += x;
        self.y += y;
        let point = self.point();
        if let Some(points) = &mut self.flex {
            points.push(point);
            return;
        }
        self.close();
        self.outline.path.push(Segment::Move(point));
    }

    fn begin(&mut self) {
        if !self.is_open {
            if !matches!(self.outline.path.last(), Some(Segment::Move(_))) {
                self.outline.path.push(Segment::Move(self.point()));
            }
            self.is_open = true;
        }
    }

    fn line_by(&mut self, x: f64, y: f64) {
        self.begin();
        self.x += x;
        self.y += y;
        self.outline.path.push(Segment::Line(self.point()));
    }

    fn curve_by(&mut self, [ax, ay, bx, by, cx, cy]: [f64; 6]) {
        self.begin();
        let points = [(ax, ay), (bx, by), (cx, cy)].map(|(x, y)| {
            self.x += x;
            self.y += y;
            self.point()
        });
        let [a, b, c] = points;
        self.outline.path.push(Segment::Curve(a, b, c));
    }

    /// Returns whether the glyph goes on after this program.
    fn run(&mut self, program: &[u8], depth: usize) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        // Decryption and the way here take time too.
        self.steps += program.len() / 64;
        let mut bytes = program.iter().copied();
        while let Some(byte) = bytes.next() {
            self.steps += 1;
            if self.steps > MAX_STEPS || self.stack.len() > 64 {
                return false;
            }
            let mut next = || f64::from(bytes.next().unwrap_or(0));
            match byte {
                32..=246 => self.stack.push(f64::from(byte) - 139.0),
                247..=250 => {
                    let value = (f64::from(byte) - 247.0) * 256.0 + next() + 108.0;
                    self.stack.push(value);
                }
                251..=254 => {
                    let value = -(f64::from(byte) - 251.0) * 256.0 - next() - 108.0;
                    self.stack.push(value);
                }
                255 => {
                    let bytes = [next(), next(), next(), next()].map(|byte| byte as u8);
                    self.stack.push(f64::from(i32::from_be_bytes(bytes)));
                }
                12 => {
                    let command = next() as u8;
                    if !self.escaped(command, depth) {
                        return false;
                    }
                }
                10 => {
                    let index = self.stack.pop().unwrap_or(-1.0);
                    let program = if index >= 0.0 {
                        self.parts.subroutine(index as usize)
                    } else {
                        None
                    };
                    let Some(program) = program else {
                        return false;
                    };
                    if !self.run(&program, depth + 1) {
                        return false;
                    }
                }
                11 => return true,
                14 => {
                    self.close();
                    return false;
                }
                _ => self.command(byte),
            }
        }
        true
    }

    fn command(&mut self, command: u8) {
        let at = |stack: &[f64], index: usize| stack.get(index).copied().unwrap_or(0.0);
        let stack = std::mem::take(&mut self.stack);
        let arg = |index| at(&stack, index);
        match command {
            4 => self.move_by(0.0, arg(0)),
            5 => self.line_by(arg(0), arg(1)),
            6 => self.line_by(arg(0), 0.0),
            7 => self.line_by(0.0, arg(0)),
            8 => self.curve_by([arg(0), arg(1), arg(2), arg(3), arg(4), arg(5)]),
            9 => self.close(),
            13 => {
                self.side = (arg(0), 0.0);
                self.outline.width = (arg(1), 0.0);
                (self.x, self.y) = self.side;
            }
            21 => self.move_by(arg(0), arg(1)),
            22 => self.move_by(arg(0), 0.0),
            30 => self.curve_by([0.0, arg(0), arg(1), arg(2), arg(3), 0.0]),
            31 => self.curve_by([arg(0), 0.0, arg(1), arg(2), 0.0, arg(3)]),
            // Hints.
            _ => {}
        }
    }

    fn escaped(&mut self, command: u8, depth: usize) -> bool {
        match command {
            12 => {
                let divisor = self.stack.pop().unwrap_or(1.0);
                let value = self.stack.pop().unwrap_or(0.0);
                self.stack
                    .push(if divisor == 0.0 { 0.0 } else { value / divisor });
            }
            16 => self.other_subroutine(),
            17 => {
                let value = self.results.pop().unwrap_or(0.0);
                self.stack.push(value);
            }
            6 => {
                // An accented character: two others at once.
                let [side, x, y, base, accent] =
                    std::array::from_fn(|index| self.stack.get(index).copied().unwrap_or(0.0));
                self.stack.clear();
                let width = self.outline.width;
                let own = self.side;
                for (code, is_accent) in [(base, false), (accent, true)] {
                    let Some(program) = self.parts.standard_glyph(code as u8) else {
                        continue;
                    };
                    let first = self.outline.path.len();
                    self.run(&program, depth + 1);
                    self.close();
                    self.stack.clear();
                    if is_accent {
                        let (dx, dy) = (own.0 - side + x, y);
                        for segment in self.outline.path.iter_mut().skip(first) {
                            shift(segment, dx, dy);
                        }
                    }
                }
                self.outline.width = width;
                return false;
            }
            7 => {
                let arg = |index: usize| self.stack.get(index).copied().unwrap_or(0.0);
                self.side = (arg(0), arg(1));
                self.outline.width = (arg(2), arg(3));
                (self.x, self.y) = self.side;
                self.stack.clear();
            }
            33 => {
                if let [x, y, ..] = *self.stack.as_slice() {
                    (self.x, self.y) = (x, y);
                }
                self.stack.clear();
            }
            _ => self.stack.clear(),
        }
        true
    }

    fn other_subroutine(&mut self) {
        let number = self.stack.pop().unwrap_or(-1.0);
        let count = self.stack.pop().unwrap_or(0.0).clamp(0.0, 64.0) as usize;
        let start = self.stack.len().saturating_sub(count);
        let mut arguments = self.stack.split_off(start);
        match number as i64 {
            1 => self.flex = Some(Vec::new()),
            2 => {}
            0 => {
                // The first point is only a reference for the other six.
                let points = self.flex.take().unwrap_or_default();
                if let [_, a, b, c, d, e, f] = *points.as_slice() {
                    self.begin();
                    self.outline.path.push(Segment::Curve(a, b, c));
                    self.outline.path.push(Segment::Curve(d, e, f));
                    (self.x, self.y) = (f.x, f.y);
                }
                self.results = vec![self.y, self.x];
            }
            // Hint replacement: the subroutine to call comes back.
            3 => self.results = vec![3.0],
            _ => {
                arguments.reverse();
                self.results = arguments;
            }
        }
    }
}

fn shift(segment: &mut Segment, dx: f64, dy: f64) {
    let move_point = |point: &mut Point| {
        point.x += dx;
        point.y += dy;
    };
    match segment {
        Segment::Move(point) | Segment::Line(point) => move_point(point),
        Segment::Curve(a, b, c) => [a, b, c].into_iter().for_each(move_point),
        Segment::Close => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Nothing;

    impl Parts for Nothing {
        fn subroutine(&self, index: usize) -> Option<Vec<u8>> {
            // 10 hlineto return
            (index == 4).then(|| vec![149, 6, 11])
        }

        fn standard_glyph(&self, _code: u8) -> Option<Vec<u8>> {
            None
        }
    }

    #[test]
    fn programs_give_outlines() {
        // 5 100 hsbw 10 20 rmoveto 4 callsubr 10 vlineto closepath endchar
        let program = [144, 239, 13, 149, 159, 21, 143, 10, 149, 7, 9, 14];
        let outline = outline(&program, &Nothing);
        assert_eq!(outline.width, (100.0, 0.0));
        let at = |x, y| Point { x, y };
        let expected = [
            Segment::Move(at(15.0, 20.0)),
            Segment::Line(at(25.0, 20.0)),
            Segment::Line(at(25.0, 30.0)),
            Segment::Close,
        ];
        assert_eq!(outline.path, expected);
    }
}
