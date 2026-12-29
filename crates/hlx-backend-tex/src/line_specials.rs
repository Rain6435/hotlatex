//! Line drawing in the specials of `tpic`, as used by `eepic`, and of emTeX.
//!
//! As in `dvips`, each drawing becomes PostScript with the commands of `special.pro`.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fmt::Write as _;

/// Points of a path or of emTeX that are kept.
const MAX_POINTS: usize = 6000;
/// Length of a dash or dot in dots at least, so that lines have a sensible number of them.
const MIN_DASH: f64 = 1.0;

/// What earlier specials on the page have set.
#[derive(Debug, Clone, Default)]
pub(crate) struct LineDrawing {
    /// In thousandths of an inch.
    path: Vec<(f64, f64)>,
    pen: f64,
    is_shaded: bool,
    /// The gray of shaded paths.
    lightness: Option<f64>,
    /// Points of emTeX in dots.
    points: HashMap<u32, (f64, f64)>,
    last: (f64, f64),
}

/// Whether the special is one of these.
pub(crate) fn is_line_special(special: &str) -> bool {
    let (command, _) = split(special);
    matches!(
        command,
        "pn" | "pa" | "fp" | "ip" | "da" | "dt" | "sp" | "ar" | "ia" | "sh" | "wh" | "bk" | "tx"
    ) || special.starts_with("em:")
}

fn split(special: &str) -> (&str, &str) {
    special
        .split_once(char::is_whitespace)
        .unwrap_or((special, ""))
}

impl LineDrawing {
    /// Returns PostScript for the special. TeX is at `at` in dots, of which there are `resolution`
    /// in an inch.
    pub(crate) fn special(&mut self, special: &str, at: (f64, f64), resolution: f64) -> String {
        if let Some(command) = special.strip_prefix("em:") {
            return self
                .emtex(command.trim(), at, resolution)
                .unwrap_or_default();
        }
        let (command, arguments) = split(special);
        let numbers: Vec<f64> = arguments
            .split_ascii_whitespace()
            .map_while(|word| word.parse().ok())
            .filter(|number: &f64| number.is_finite())
            .collect();
        let dots = resolution / 1000.0;
        let place = |(x, y): (f64, f64)| (at.0 + x * dots, at.1 + y * dots);
        match (command, numbers.as_slice()) {
            ("pn", [size, ..]) => {
                self.pen = size * dots;
                format!("{:.2} setlinewidth\n", self.pen)
            }
            ("pa", [x, y, ..]) => {
                if self.path.len() < MAX_POINTS {
                    self.path.push((*x, *y));
                }
                String::new()
            }
            ("fp", _) => {
                let path: Vec<_> = std::mem::take(&mut self.path)
                    .into_iter()
                    .map(place)
                    .collect();
                let mut code = self.fill(&path);
                if path.len() > 1 {
                    code.push_str("np ");
                    write_path(&mut code, &path, path.first() == path.last());
                    code.push_str("st\n");
                }
                code
            }
            ("ip", _) => {
                let path: Vec<_> = std::mem::take(&mut self.path)
                    .into_iter()
                    .map(place)
                    .collect();
                self.fill(&path)
            }
            ("da" | "dt", [length, ..]) if *length > 0.0 => {
                let path: Vec<_> = std::mem::take(&mut self.path)
                    .into_iter()
                    .map(place)
                    .collect();
                let mut code = self.fill(&path);
                self.write_dashes(&mut code, &path, length * resolution, command == "dt");
                code
            }
            ("sp", _) => {
                let path: Vec<_> = std::mem::take(&mut self.path)
                    .into_iter()
                    .map(place)
                    .collect();
                let mut code = String::new();
                let dash = numbers.first().map(|length| length * resolution);
                let dash = dash.filter(|length| length.abs() >= MIN_DASH);
                match dash {
                    Some(length) if length < 0.0 => {
                        let space = (-length - self.pen).abs();
                        let _ = write!(code, "[{:.2} {space:.2}] 0 setdash ", self.pen);
                    }
                    Some(length) => {
                        let _ = write!(code, "[{length:.2}] 0 setdash ");
                    }
                    None => {}
                }
                write_spline(&mut code, &path);
                if dash.is_some() {
                    code.push_str("[] 0 setdash\n");
                }
                code
            }
            ("ar" | "ia", [x, y, across, up, start, end, ..]) => {
                let mut code = String::new();
                let (x, y) = place((*x, *y));
                let (across, up) = (across * dots, up * dots);
                let arc = format!(
                    "np {x:.2} {y:.2} {across:.2} {up:.2} {:.4} {:.4} ellipse ",
                    start.to_degrees(),
                    end.to_degrees()
                );
                if std::mem::take(&mut self.is_shaded) {
                    code.push_str(&arc);
                    code.push_str("fil 0 setgray\n");
                }
                if command == "ar" {
                    #[expect(clippy::float_cmp, reason = "a dot has the same number twice")]
                    if start == end {
                        let angle = (start + end) / 2.0;
                        let dot = (x + across * angle.cos(), y + up * angle.sin());
                        code.push_str("np ");
                        write_path(&mut code, &[dot, (dot.0 + 1.0, dot.1 + 1.0)], false);
                    } else {
                        code.push_str(&arc);
                    }
                    code.push_str("st\n");
                }
                code
            }
            ("sh", _) => {
                if let Some(darkness) = numbers.first().filter(|level| (0.0..=1.0).contains(*level))
                {
                    self.lightness = Some(1.0 - darkness);
                }
                self.shade(self.lightness.unwrap_or(0.5))
            }
            ("wh", _) => self.shade(1.0),
            ("bk", _) => self.shade(0.0),
            ("tx", _) => {
                let digits = arguments.chars().filter_map(|digit| digit.to_digit(16));
                let (count, dark) = digits.fold((0, 0), |(count, dark), digit| {
                    (count + 4, dark + digit.count_ones())
                });
                if count > 0 {
                    self.lightness = Some(1.0 - f64::from(dark) / f64::from(count));
                }
                self.is_shaded = true;
                String::new()
            }
            _ => String::new(),
        }
    }

    fn shade(&mut self, lightness: f64) -> String {
        self.is_shaded = true;
        format!("{lightness:.3} setgray\n")
    }

    /// Fills the path if that was asked for.
    fn fill(&mut self, path: &[(f64, f64)]) -> String {
        let mut code = String::new();
        if path.len() > 1 && std::mem::take(&mut self.is_shaded) {
            code.push_str("np ");
            write_path(&mut code, path, true);
            code.push_str("fil 0 setgray\n");
        }
        code
    }

    /// Both ends of each line have a dash or a dot.
    fn write_dashes(&self, code: &mut String, path: &[(f64, f64)], length: f64, is_dotted: bool) {
        code.push_str("np ");
        let wanted = length.max(MIN_DASH);
        for line in path.windows(2) {
            let &[from, to] = line else {
                continue;
            };
            let mut distance = (from.0 - to.0).hypot(from.1 - to.1);
            if is_dotted {
                distance -= self.pen;
            }
            let mut count = (distance / wanted + 0.5).floor().max(1.0);
            if !is_dotted && count > 2.0 && count % 2.0 == 0.0 {
                let error = |count: f64| (wanted - distance / count).abs();
                count += if error(count - 1.0) < error(count + 1.0) {
                    -1.0
                } else {
                    1.0
                };
            }
            let dash = match distance / count {
                dash if dash > 0.0 => dash,
                _ => 1.0,
            };
            if is_dotted {
                let space = (dash - self.pen).abs();
                let _ = write!(code, "[{:.2} {space:.2}] 0 setdash ", self.pen);
            } else {
                let _ = write!(code, "[{dash:.2}] 0 setdash ");
            }
            write_path(code, &[from, to], false);
            code.push_str("st\n");
        }
        code.push_str("[] 0 setdash\n");
    }

    fn emtex(&mut self, command: &str, at: (f64, f64), resolution: f64) -> Option<String> {
        let mut code = String::new();
        if let Some(width) = command.strip_prefix("linewidth") {
            let _ = writeln!(code, "{:.1} setlinewidth", length(width, resolution)?);
        } else if command.starts_with("moveto") {
            self.last = at;
        } else if command.starts_with("lineto") {
            code.push_str("np ");
            write_path(&mut code, &[self.last, at], false);
            code.push_str("st\n");
            self.last = at;
        } else if let Some(number) = command.strip_prefix("point") {
            let number = number.split(',').next()?.trim().parse().ok()?;
            if self.points.len() < MAX_POINTS {
                self.points.insert(number, at);
            }
        } else if let Some(arguments) = command.strip_prefix("line") {
            let mut arguments = arguments.split(',').map(str::trim);
            let mut point = || {
                // The letter says how the end of the line is cut.
                let number = arguments.next()?.trim_end_matches(['h', 'v', 'p']);
                self.points.get(&number.trim().parse().ok()?).copied()
            };
            let ends = [point()?, point()?];
            let width = arguments.next().and_then(|width| length(width, resolution));
            code.push_str("np ");
            if let Some(width) = width {
                let _ = write!(code, "currentlinewidth {width:.1} setlinewidth ");
            }
            write_path(&mut code, &ends, false);
            code.push_str("st ");
            if width.is_some() {
                code.push_str("setlinewidth");
            }
            code.push('\n');
        }
        Some(code)
    }
}

/// Reads a length such as `0.4pt` in dots.
fn length(text: &str, resolution: f64) -> Option<f64> {
    let text = text.trim();
    let unit = text.find(|next: char| next.is_ascii_alphabetic())?;
    let (number, unit) = text.split_at(unit);
    let per_inch = match unit.get(..2)? {
        "in" => 1.0,
        "cm" => 2.54,
        "mm" => 25.4,
        "pt" => 72.27,
        "bp" => 72.0,
        "pc" => 72.27 / 12.0,
        "dd" => 72.27 * 1157.0 / 1238.0,
        "cc" => 72.27 * 1157.0 / 1238.0 / 12.0,
        "sp" => 72.27 * 65536.0,
        _ => return None,
    };
    let number: f64 = number.trim().parse().ok()?;
    number.is_finite().then_some(number / per_inch * resolution)
}

fn write_path(code: &mut String, path: &[(f64, f64)], is_closed: bool) {
    for (index, (x, y)) in path.iter().enumerate() {
        let command = if index == 0 { "a" } else { "li" };
        let _ = write!(code, "{x:.2} {y:.2} {command} ");
    }
    if is_closed {
        code.push_str("closepath ");
    }
}

/// Draws a curve that touches each line of the path in its middle.
fn write_spline(code: &mut String, path: &[(f64, f64)]) {
    let [first, second, ..] = path else {
        return;
    };
    let between = |a: (f64, f64), b: (f64, f64), part: f64| {
        (a.0 + (b.0 - a.0) * part, a.1 + (b.1 - a.1) * part)
    };
    code.push_str("np ");
    write_path(code, &[*first, between(*first, *second, 0.5)], false);
    for points in path.windows(3) {
        let &[before, at, after] = points else {
            continue;
        };
        for (x, y) in [
            between(before, at, 5.0 / 6.0),
            between(at, after, 1.0 / 6.0),
            between(at, after, 0.5),
        ] {
            let _ = write!(code, "{x:.2} {y:.2} ");
        }
        code.push_str("curveto ");
    }
    if let Some((x, y)) = path.last() {
        let _ = writeln!(code, "{x:.2} {y:.2} li st");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The code for all specials together, with 1000 dots per inch.
    fn draw(specials: &[&str]) -> String {
        let mut lines = LineDrawing::default();
        specials
            .iter()
            .map(|special| lines.special(special, (100.0, 200.0), 1000.0))
            .collect()
    }

    #[test]
    fn paths_are_filled_and_drawn() {
        let code = draw(&["pn 8", "pa 0 0", "pa 50 0", "pa 50 50", "sh 0.25", "fp"]);
        let path = "np 100.00 200.00 a 150.00 200.00 li 150.00 250.00 li ";
        assert_eq!(
            code,
            format!("8.00 setlinewidth\n0.750 setgray\n{path}closepath fil 0 setgray\n{path}st\n")
        );
        // Invisible, and not filled a second time.
        assert_eq!(draw(&["pa 0 0", "pa 50 0", "ip"]), "");
    }

    #[test]
    fn dashes_end_at_both_ends_of_a_line() {
        let code = draw(&["pa 0 0", "pa 100 0", "da 0.022"]);
        assert!(code.contains("[20.00] 0 setdash"), "{code}");
        let code = draw(&["pn 10", "pa 0 0", "pa 110 0", "dt 0.026"]);
        assert!(code.contains("[10.00 15.00] 0 setdash"), "{code}");
    }

    #[test]
    fn arcs_and_splines_are_drawn() {
        let code = draw(&["ar 10 20 30 40 0 3.14159265"]);
        let arc = "np 110.00 220.00 30.00 40.00 0.0000 180.0000 ellipse st\n";
        assert_eq!(code, arc);
        let code = draw(&["pa 0 0", "pa 60 0", "pa 60 60", "sp"]);
        let curve = "130.00 200.00 li 150.00 200.00 160.00 210.00 160.00 230.00 curveto \
                     160.00 260.00 li st\n";
        assert!(code.ends_with(curve), "{code}");
    }

    #[test]
    fn emtex_connects_its_points() {
        let mut lines = LineDrawing::default();
        let mut at = |special, x| lines.special(special, (x, 0.0), 1000.0);
        assert_eq!(at("em:linewidth 0.1in", 0.0), "100.0 setlinewidth\n");
        assert_eq!(at("em:point 1", 5.0), "");
        assert_eq!(at("em:point 12", 9.0), "");
        assert_eq!(
            at("em:line 1h, 12v, 25.4mm", 0.0),
            "np currentlinewidth 1000.0 setlinewidth 5.00 0.00 a 9.00 0.00 li st setlinewidth\n"
        );
        assert_eq!(at("em:line 1,3", 0.0), "");
        assert_eq!(at("em:moveto", 3.0), "");
        assert_eq!(at("em:lineto", 4.0), "np 3.00 0.00 a 4.00 0.00 li st\n");
    }

    #[test]
    fn malformed_specials_draw_nothing() {
        for special in [
            "pn", "pa 1", "pa x y", "fp", "da", "da 0", "sp", "ar 1 2", "em:", "em:line",
        ] {
            assert!(is_line_special(special));
            assert!(!draw(&[special]).contains("a "), "{special}");
        }
        assert!(!is_line_special("pdf:x"));
        assert!(!is_line_special("shape"));
    }
}
