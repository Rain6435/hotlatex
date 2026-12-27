//! Parsers for `pdftex.map` font maps and PostScript encoding (`.enc`) files.

use std::collections::HashMap;

/// How a TeX font name maps to an outline font.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MapEntry {
    /// Font file name (`.pfb`, `.ttf`, `.otf`).
    pub(crate) font_file: String,
    /// Encoding file overriding the font's own encoding.
    pub(crate) encoding_file: Option<String>,
    /// Horizontal shear, from `SlantFont`.
    pub(crate) slant: f32,
    /// Horizontal stretch, from `ExtendFont`.
    pub(crate) extend: f32,
}

/// Parsed font map.
#[derive(Debug, Clone, Default)]
pub(crate) struct FontMap {
    entries: HashMap<String, MapEntry>,
}

impl FontMap {
    pub(crate) fn parse(text: &str) -> Self {
        let mut entries = HashMap::new();
        for line in text.lines() {
            if let Some((name, entry)) = parse_line(line) {
                entries.entry(name).or_insert(entry);
            }
        }
        Self { entries }
    }

    pub(crate) fn get(&self, name: &str) -> Option<&MapEntry> {
        self.entries.get(name)
    }
}

/// Parses `tfmname [psname] ["specials"] [<encoding] [<font]`. Fonts without a file are skipped.
fn parse_line(line: &str) -> Option<(String, MapEntry)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with(['%', '#', ';', '*']) {
        return None;
    }
    // Text at odd positions is quoted.
    let mut words = String::new();
    let mut specials = String::new();
    for (index, part) in line.split('"').enumerate() {
        let target = if index % 2 == 0 {
            &mut words
        } else {
            &mut specials
        };
        target.push_str(part);
        target.push(' ');
    }

    // `<file`, `<<file`, `<[file` and `< file` all name a file.
    let words = words.replace('<', " <");
    let mut tokens = words.split_whitespace();
    let name = tokens.next()?.to_owned();
    let mut font_file = None;
    let mut encoding_file = None;
    let mut expect_file = false;
    for token in tokens {
        let file = token.trim_start_matches(['<', '[']);
        if !token.starts_with('<') && !expect_file {
            continue;
        }
        expect_file = file.is_empty();
        if expect_file {
            continue;
        }
        if token.starts_with("<[") || file.ends_with(".enc") {
            encoding_file = Some(file.to_owned());
        } else {
            font_file = Some(file.to_owned());
        }
    }

    let tokens: Vec<&str> = specials.split_whitespace().collect();
    let option = |key: &str| {
        let index = tokens.iter().position(|token| *token == key)?;
        let value: f32 = tokens.get(index.checked_sub(1)?)?.parse().ok()?;
        (value.abs() <= 10.0).then_some(value)
    };
    let entry = MapEntry {
        font_file: font_file?,
        encoding_file,
        slant: option("SlantFont").unwrap_or(0.0),
        extend: option("ExtendFont").filter(|v| *v != 0.0).unwrap_or(1.0),
    };
    Some((name, entry))
}

/// Parses the glyph names of a PostScript encoding vector: `/Name [ /glyph ... ] def`.
pub(crate) fn parse_encoding(text: &str) -> Option<Vec<String>> {
    let text: String = text
        .lines()
        .map(|line| line.split('%').next().unwrap_or(line))
        .collect::<Vec<_>>()
        .join(" ");
    let (_, rest) = text.split_once('[')?;
    let (body, _) = rest.split_once(']')?;
    let names = body.split('/').skip(1).map(|name| name.trim().to_owned());
    Some(names.take(256).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_map_lines() {
        let map = FontMap::parse(
            "% comment\n\
             cmr10 CMR10 <cmr10.pfb\n\
             ptmro8r NimbusRomNo9L-Regu \" .167 SlantFont TeXBase1Encoding ReEncodeFont \" <8r.enc <utmr8a.pfb\n\
             narrow Sans \".82 ExtendFont\" <[tex.enc < uhvr8a.pfb\n\
             tight Sans \"Enc ReEncodeFont\"<8r.enc<uhvr8a.pfb\n\
             base14 Times-Roman\n\
             cmr10 Other <other.pfb\n",
        );
        let plain = MapEntry {
            font_file: "cmr10.pfb".to_owned(),
            encoding_file: None,
            slant: 0.0,
            extend: 1.0,
        };
        assert_eq!(map.get("cmr10"), Some(&plain));
        let slanted = map.get("ptmro8r").unwrap();
        assert_eq!(slanted.font_file, "utmr8a.pfb");
        assert_eq!(slanted.encoding_file.as_deref(), Some("8r.enc"));
        assert_eq!((slanted.slant, slanted.extend), (0.167, 1.0));
        let narrow = map.get("narrow").unwrap();
        assert_eq!(narrow.font_file, "uhvr8a.pfb");
        assert_eq!(narrow.encoding_file.as_deref(), Some("tex.enc"));
        assert_eq!(narrow.extend, 0.82);
        let tight = map.get("tight").unwrap();
        assert_eq!(tight.font_file, "uhvr8a.pfb");
        assert_eq!(tight.encoding_file.as_deref(), Some("8r.enc"));
        assert!(map.get("base14").is_none());
    }

    #[test]
    fn parses_encoding_vectors() {
        let text = "% [ /ignored ]\n/Enc [ % 0x00\n /.notdef/Euro\n/A /B % /C\n] def";
        assert_eq!(
            parse_encoding(text).unwrap(),
            [".notdef", "Euro", "A", "B"].map(str::to_owned)
        );
        assert!(parse_encoding("no vector").is_none());
    }
}
