//! PostScript figures and transforms as `dvips` takes them from specials.

#![forbid(unsafe_code)]

use std::cell::RefCell;

use hlx_ps::FontSource;

use crate::fonts::FontFiles;

type Matrix = [f64; 6];

/// Units of `startTexFig`: scaled points in a PostScript point.
const SP_PER_BP: f64 = 65_781.76;

/// The matrix that does `first` and then `then`.
pub(crate) fn product(first: Matrix, then: Matrix) -> Matrix {
    let [a, b, c, d, e, f] = first;
    let [g, h, i, j, k, l] = then;
    [
        a * g + b * i,
        a * h + b * j,
        c * g + d * i,
        c * h + d * j,
        e * g + f * i + k,
        e * h + f * j + l,
    ]
}

/// A figure from a special, `PSfile=fig.eps llx=0 ...`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct FigureSpecial {
    pub(crate) path: String,
    /// The rest of the special.
    pub(crate) options: String,
    offset: [f64; 2],
    /// In percent.
    scale: [Option<f64>; 2],
    angle: f64,
    /// The box in the figure that gets the size in `size`.
    area: [Option<f64>; 4],
    /// In tenths of a point.
    size: [Option<f64>; 2],
    clips: bool,
}

/// Where a figure goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Placement {
    /// From the coordinates of the figure, whose bounding box has its lower left corner at the
    /// origin, to those around the current point.
    pub(crate) matrix: Matrix,
    /// The part of the figure that shows, if not all of it does.
    pub(crate) clip: Option<[f64; 4]>,
}

impl FigureSpecial {
    pub(crate) fn parse(special: &str) -> Option<Self> {
        let name = special.get(..6)?;
        if name != "PSfile" && name != "psfile" {
            return None;
        }
        let value = special[6..].trim_start().strip_prefix('=')?.trim_start();
        let (path, rest) = match value.strip_prefix('"') {
            Some(quoted) => quoted.split_once('"')?,
            None => value.split_once(char::is_whitespace).unwrap_or((value, "")),
        };
        // A command such as "`zcat fig.ps.gz" has no figure to read.
        if path.is_empty() || path.starts_with('`') {
            return None;
        }
        let mut figure = Self {
            path: path.to_owned(),
            options: rest.to_owned(),
            ..Self::default()
        };
        let rest = rest.replace('=', " = ");
        let words: Vec<&str> = rest.split_ascii_whitespace().collect();
        for (at, word) in words.iter().enumerate() {
            let number = || match words.get(at + 1..at + 3) {
                Some(["=", number]) => number.parse::<f64>().ok().filter(|n| n.is_finite()),
                _ => None,
            };
            match *word {
                "hoffset" => figure.offset[0] = number().unwrap_or(0.0),
                "voffset" => figure.offset[1] = number().unwrap_or(0.0),
                "hscale" => figure.scale[0] = number(),
                "vscale" => figure.scale[1] = number(),
                "angle" => figure.angle = number().unwrap_or(0.0),
                "llx" => figure.area[0] = number(),
                "lly" => figure.area[1] = number(),
                "urx" => figure.area[2] = number(),
                "ury" => figure.area[3] = number(),
                "rwi" => figure.size[0] = number(),
                "rhi" => figure.size[1] = number(),
                "clip" => figure.clips = true,
                _ => {}
            }
        }
        Some(figure)
    }

    /// Places a figure with the bounding box `found`.
    /// Only specials from LaTeX for XeTeX may be `for_xetex`.
    pub(crate) fn place(&self, found: [f64; 4], for_xetex: bool) -> Placement {
        let [left, bottom, right, top] = found;
        let whole = [0.0, 0.0, right - left, top - bottom];
        let given = self.area.map(|side| side.unwrap_or(0.0));
        // LaTeX's driver for XeTeX counts from the corner of the bounding box, but all others give
        // the numbers of the PostScript program.
        let near = |a: [f64; 4], b: [f64; 4]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1.0);
        let inside = given[0] >= -1.0
            && given[1] >= -1.0
            && given[2] <= whole[2] + 1.0
            && given[3] <= whole[3] + 1.0;
        let has_area = self.area[2].is_some() && self.area[3].is_some();
        let is_relative = for_xetex && has_area && inside && !near(given, found);
        let origin = if is_relative {
            [0.0, 0.0]
        } else {
            [left, bottom]
        };

        let [across, up] = self.scale.map(|scale| scale.unwrap_or(100.0) / 100.0);
        let (sin, cos) = self.angle.to_radians().sin_cos();
        let outer = product(
            product(
                [cos, sin, -sin, cos, 0.0, 0.0],
                [across, 0.0, 0.0, up, 0.0, 0.0],
            ),
            [1.0, 0.0, 0.0, 1.0, self.offset[0], self.offset[1]],
        );
        let ratio = |size: Option<f64>, from: f64, to: f64| {
            let size = size? / 10.0;
            (to > from).then(|| size / (to - from))
        };
        let across = ratio(self.size[0], given[0], given[2]);
        let up = ratio(self.size[1], given[1], given[3]);
        let inner = match (across, up) {
            (None, None) => [1.0, 0.0, 0.0, 1.0, origin[0], origin[1]],
            (across, up) => {
                let x = across.or(up).unwrap_or(1.0);
                let y = up.or(across).unwrap_or(1.0);
                let shift = [origin[0] - given[0], origin[1] - given[1]];
                [x, 0.0, 0.0, y, x * shift[0], y * shift[1]]
            }
        };
        let clip = [
            given[0] - origin[0],
            given[1] - origin[1],
            given[2] - origin[0],
            given[3] - origin[1],
        ];
        Placement {
            matrix: product(inner, outer),
            clip: (self.clips && has_area && !near(clip, whole)).then_some(clip),
        }
    }
}

/// What a `ps:` special does that needs no PostScript interpreter.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PsCommand {
    Save,
    Restore,
    /// Counterclockwise, in degrees, about the current point.
    Rotate(f64),
    Scale(f64, f64),
    /// The size of the figure that follows and its bounding box, from `psfig`.
    StartFigure([f64; 6]),
    PlotFile(String),
    EndFigure,
    /// Clips to the bounding box, which happens anyway.
    Nothing,
}

/// Recognizes what LaTeX's `dvips` driver and `psfig` write.
pub(crate) fn parse_command(special: &str) -> Option<Vec<PsCommand>> {
    let body = special.strip_prefix("ps:")?;
    let body = body.strip_prefix(':').unwrap_or(body);
    let body = body.strip_prefix("[begin]").unwrap_or(body);
    let body = body.strip_prefix("[end]").unwrap_or(body);
    let words: Vec<&str> = body.split_ascii_whitespace().collect();
    let number = |word: &str| word.parse::<f64>().ok().filter(|n| n.is_finite());
    Some(match *words.as_slice() {
        ["plotfile", path, ..] => vec![PsCommand::PlotFile(path.to_owned())],
        ["endTexFig"] => vec![PsCommand::EndFigure],
        ["doclip"] => vec![PsCommand::Nothing],
        ["currentpoint", "grestore", "moveto"] => vec![PsCommand::Restore],
        [ref values @ .., "startTexFig"] if values.len() == 6 => {
            let mut numbers = [0.0; 6];
            for (to, value) in numbers.iter_mut().zip(values) {
                *to = number(value)? / SP_PER_BP;
            }
            vec![PsCommand::StartFigure(numbers)]
        }
        [
            "gsave",
            "currentpoint",
            "currentpoint",
            "translate",
            angle,
            "neg",
            "rotate",
            ref rest @ ..,
        ] if is_way_back(rest) => {
            vec![PsCommand::Save, PsCommand::Rotate(number(angle)?)]
        }
        [
            "currentpoint",
            "currentpoint",
            "translate",
            x,
            y,
            "scale",
            ref rest @ ..,
        ] if is_way_back(rest) => {
            vec![PsCommand::Scale(number(x)?, number(y)?)]
        }
        [
            "currentpoint",
            "currentpoint",
            "translate",
            one,
            x,
            "div",
            other,
            y,
            "div",
            "scale",
            ref rest @ ..,
        ] if is_way_back(rest) => {
            let (x, y) = (number(one)? / number(x)?, number(other)? / number(y)?);
            (x.is_finite() && y.is_finite()).then_some(vec![PsCommand::Scale(x, y)])?
        }
        _ => return None,
    })
}

/// Whether `words` move the origin back from the current point.
fn is_way_back(words: &[&str]) -> bool {
    words == ["neg", "exch", "neg", "exch", "translate"]
}

/// Lets a figure use the fonts of the TeX tree.
pub(crate) struct FigureFonts<'a>(pub(crate) RefCell<&'a mut dyn FontFiles>);

impl FontSource for FigureFonts<'_> {
    fn load(&self, name: &str) -> Option<Vec<u8>> {
        let mut files = self.0.try_borrow_mut().ok()?;
        files.find(name).map(|bytes| bytes.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where a point of the figure, in its own coordinates, ends up around the current point.
    fn place(special: &str, area: [f64; 4], (x, y): (f64, f64)) -> (f64, f64) {
        let figure = FigureSpecial::parse(special).unwrap();
        let [a, b, c, d, e, f] = figure.place(area, true).matrix;
        let (x, y) = (x - area[0], y - area[1]);
        let round = |value: f64| (value * 1000.0).round() / 1000.0;
        (round(a * x + c * y + e), round(b * x + d * y + f))
    }

    const AREA: [f64; 4] = [50.0, 100.0, 250.0, 200.0];

    #[test]
    fn drivers_give_boxes_in_two_ways() {
        let dvips = "PSfile=\"a b.eps\" llx=50 lly=100 urx=250 ury=200 rwi=1000";
        assert_eq!(FigureSpecial::parse(dvips).unwrap().path, "a b.eps");
        assert_eq!(place(dvips, AREA, (50.0, 100.0)), (0.0, 0.0));
        assert_eq!(place(dvips, AREA, (250.0, 200.0)), (100.0, 50.0));
        let xetex = "PSfile=\"a.eps\" urx=200 ury=100 rwi=1000 rhi=1000";
        assert_eq!(place(xetex, AREA, (50.0, 100.0)), (0.0, 0.0));
        assert_eq!(place(xetex, AREA, (250.0, 200.0)), (100.0, 100.0));
    }

    #[test]
    fn figures_without_a_size_keep_their_place() {
        let special = "psfile=a.ps hoffset=-50 voffset = 10 hscale=50 vscale=50";
        assert_eq!(place(special, AREA, (100.0, 100.0)), (0.0, 60.0));
        let special = "psfile=a.ps angle=90";
        assert_eq!(place(special, AREA, (100.0, 150.0)), (-150.0, 100.0));
    }

    #[test]
    fn a_clip_is_only_kept_where_it_cuts() {
        let clip = |special: &str| {
            FigureSpecial::parse(special)
                .unwrap()
                .place(AREA, true)
                .clip
        };
        assert_eq!(
            clip("PSfile=a.eps llx=50 lly=100 urx=250 ury=200 clip"),
            None
        );
        let cut = "PSfile=a.eps llx=20 lly=30 urx=100 ury=60 rwi=800 clip";
        assert_eq!(clip(cut), Some([20.0, 30.0, 100.0, 60.0]));
        assert_eq!(place(cut, AREA, (70.0, 130.0)), (0.0, 0.0));
    }

    #[test]
    fn other_specials_are_no_figures() {
        assert_eq!(FigureSpecial::parse("PSfile"), None);
        assert_eq!(FigureSpecial::parse("PSfile=\"`zcat a.ps.gz\""), None);
        assert_eq!(FigureSpecial::parse("papersize=1in,2in"), None);
        assert_eq!(FigureSpecial::parse("ééé"), None);
    }

    #[test]
    fn commands_of_the_dvips_driver_are_known() {
        let back = "neg exch neg exch translate";
        let rotate = format!("ps: gsave currentpoint currentpoint translate 90 neg rotate {back}");
        assert_eq!(
            parse_command(&rotate),
            Some(vec![PsCommand::Save, PsCommand::Rotate(90.0)])
        );
        let scale = format!("ps: currentpoint currentpoint translate 1 2 div 1 4 div scale {back}");
        assert_eq!(
            parse_command(&scale),
            Some(vec![PsCommand::Scale(0.5, 0.25)])
        );
        let start = "ps::[begin] 6578176 3289088 0 0 6578176 6578176 startTexFig ";
        let commands = parse_command(start);
        let Some([PsCommand::StartFigure(numbers)]) = commands.as_deref() else {
            panic!("no figure");
        };
        assert_eq!(
            numbers.map(f64::round),
            [100.0, 50.0, 0.0, 0.0, 100.0, 100.0]
        );
        assert_eq!(parse_command("ps: 0 0 moveto"), None);
    }
}
