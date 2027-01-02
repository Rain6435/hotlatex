use std::fmt::Write as _;

use hlx_scene::DocumentInfo;

use crate::error::PdfError;
use crate::properties::{InfoTexts, clean_text};

/// Compact, royalty-free (CC0 1.0) sRGB ICC profile embedded as `/OutputIntent` for PDF/A-4.
pub(crate) const SRGB_ICC_PROFILE: &[u8] = include_bytes!("../assets/sRGB-v2-magic.icc");

/// Authoring tool of documents that do not name one.
const DEFAULT_CREATOR: &str = "hotlatex";

/// Target PDF standard / compliance profile for clean compacted export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ExportProfile {
    /// Clean ISO 32000-2 (PDF 2.0) with compressed object streams, subsetted fonts, and a single
    /// `/Type /XRef` stream.
    #[default]
    StandardPdf20,
    /// Archival PDF/A-4 (ISO 19005-4) based on PDF 2.0.
    PdfA4,
    /// Accessible Tagged PDF/UA-2 (ISO 14289-2) based on PDF 2.0.
    PdfUA2,
    /// Dual-conformance PDF/A-4 + PDF/UA-2 archival and accessible PDF 2.0.
    PdfA4AndUA2,
}

impl ExportProfile {
    /// Returns `true` when PDF/A-4 (ISO 19005-4) rules apply.
    #[must_use]
    pub const fn is_pdf_a4(self) -> bool {
        matches!(self, Self::PdfA4 | Self::PdfA4AndUA2)
    }

    /// Returns `true` when PDF/UA-2 (ISO 14289-2) rules apply.
    #[must_use]
    pub const fn is_pdf_ua2(self) -> bool {
        matches!(self, Self::PdfUA2 | Self::PdfA4AndUA2)
    }

    /// Returns `true` when an uncompressed clear-text ISO 16684 XMP metadata stream is required.
    #[must_use]
    pub const fn requires_xmp(self) -> bool {
        self.is_pdf_a4() || self.is_pdf_ua2()
    }

    /// Returns `true` when Tagged PDF structure trees and marked content sequences are required.
    #[must_use]
    pub const fn requires_tagged(self) -> bool {
        self.is_pdf_ua2()
    }
}

/// Deterministic, timezone-aware timestamp for XMP and PDF metadata (never reads system clock).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PdfDate {
    /// Four-digit calendar year (`1..=9999`).
    pub year: u16,
    /// Calendar month (`1..=12`).
    pub month: u8,
    /// Day of month (`1..=31`).
    pub day: u8,
    /// Hour of day (`0..=23`).
    pub hour: u8,
    /// Minute of hour (`0..=59`).
    pub minute: u8,
    /// Second of minute (`0..=59`).
    pub second: u8,
    /// Signed offset from UTC in minutes (`-720..=840`, i.e., `-12:00..=+14:00`).
    pub utc_offset_minutes: i16,
}

impl PdfDate {
    /// Constructs a validated [`PdfDate`].
    pub fn new(
        year: u16,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
        utc_offset_minutes: i16,
    ) -> Result<Self, PdfError> {
        if !(1..=9999).contains(&year) {
            return Err(PdfError::InvalidDate {
                reason: format!("year {year} out of range 1..=9999"),
            });
        }
        if !(1..=12).contains(&month) {
            return Err(PdfError::InvalidDate {
                reason: format!("month {month} out of range 1..=12"),
            });
        }
        let max_day = match month {
            2 if year.is_multiple_of(4)
                && (!year.is_multiple_of(100) || year.is_multiple_of(400)) =>
            {
                29
            }
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        if !(1..=max_day).contains(&day) {
            return Err(PdfError::InvalidDate {
                reason: format!("day {day} out of range 1..={max_day} for month {month}"),
            });
        }
        if hour > 23 {
            return Err(PdfError::InvalidDate {
                reason: format!("hour {hour} out of range 0..=23"),
            });
        }
        if minute > 59 {
            return Err(PdfError::InvalidDate {
                reason: format!("minute {minute} out of range 0..=59"),
            });
        }
        if second > 59 {
            return Err(PdfError::InvalidDate {
                reason: format!("second {second} out of range 0..=59"),
            });
        }
        if !(-720..=840).contains(&utc_offset_minutes) {
            return Err(PdfError::InvalidDate {
                reason: format!("utc_offset_minutes {utc_offset_minutes} out of range -720..=840"),
            });
        }
        Ok(Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
            utc_offset_minutes,
        })
    }

    /// Constructs a validated UTC [`PdfDate`] (`utc_offset_minutes = 0`).
    pub fn utc(
        year: u16,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
    ) -> Result<Self, PdfError> {
        Self::new(year, month, day, hour, minute, second, 0)
    }

    /// Formats this timestamp as ISO 8601 for XMP metadata (e.g., `"2026-01-15T12:30:00Z"`).
    #[must_use]
    pub fn to_iso8601(&self) -> String {
        let mut out = String::with_capacity(25);
        let _ = write!(
            out,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        );
        if self.utc_offset_minutes == 0 {
            out.push('Z');
        } else {
            let sign = if self.utc_offset_minutes < 0 {
                '-'
            } else {
                '+'
            };
            let abs = self.utc_offset_minutes.unsigned_abs();
            let _ = write!(out, "{sign}{:02}:{:02}", abs / 60, abs % 60);
        }
        out
    }

    /// Formats this timestamp as a PDF date string (e.g., `"D:20260115123000Z"`).
    #[must_use]
    pub fn to_pdf_string(&self) -> String {
        let mut out = String::with_capacity(23);
        let _ = write!(
            out,
            "D:{:04}{:02}{:02}{:02}{:02}{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        );
        if self.utc_offset_minutes == 0 {
            out.push('Z');
        } else {
            let sign = if self.utc_offset_minutes < 0 {
                '-'
            } else {
                '+'
            };
            let abs = self.utc_offset_minutes.unsigned_abs();
            let _ = write!(out, "{sign}{:02}'{:02}'", abs / 60, abs % 60);
        }
        out
    }

    /// Parses a PDF date string (ISO 32000-2 §7.9.4), e.g., `"D:20260115123000Z"` or
    /// `"D:20260115123000-08'00'"`. Returns `None` if malformed or out of range.
    #[must_use]
    pub fn parse_pdf_string(input: &str) -> Option<Self> {
        let s = input.trim();
        let s = s.strip_prefix("D:").unwrap_or(s);
        let bytes = s.as_bytes();
        if bytes.len() < 4 {
            return None;
        }
        let year = parse_digits(bytes, 0, 4)? as u16;
        let mut pos = 4;
        let month = if bytes.len() >= pos + 2 && bytes[pos].is_ascii_digit() {
            let v = parse_digits(bytes, pos, 2)? as u8;
            pos += 2;
            v
        } else {
            1
        };
        let day = if bytes.len() >= pos + 2 && bytes[pos].is_ascii_digit() {
            let v = parse_digits(bytes, pos, 2)? as u8;
            pos += 2;
            v
        } else {
            1
        };
        let hour = if bytes.len() >= pos + 2 && bytes[pos].is_ascii_digit() {
            let v = parse_digits(bytes, pos, 2)? as u8;
            pos += 2;
            v
        } else {
            0
        };
        let minute = if bytes.len() >= pos + 2 && bytes[pos].is_ascii_digit() {
            let v = parse_digits(bytes, pos, 2)? as u8;
            pos += 2;
            v
        } else {
            0
        };
        let second = if bytes.len() >= pos + 2 && bytes[pos].is_ascii_digit() {
            let v = parse_digits(bytes, pos, 2)? as u8;
            pos += 2;
            v
        } else {
            0
        };
        let utc_offset_minutes = match bytes.get(pos) {
            None | Some(b'Z') => {
                if pos + usize::from(bytes.get(pos) == Some(&b'Z')) != bytes.len() {
                    return None;
                }
                0
            }
            Some(sign @ (b'+' | b'-')) => {
                let mult: i16 = if *sign == b'-' { -1 } else { 1 };
                pos += 1;
                let off_h = parse_digits(bytes, pos, 2)? as i16;
                pos += 2;
                if bytes.get(pos) == Some(&b'\'') {
                    pos += 1;
                }
                let off_m = if bytes.len() >= pos + 2 && bytes[pos].is_ascii_digit() {
                    let v = parse_digits(bytes, pos, 2)? as i16;
                    pos += 2;
                    v
                } else {
                    0
                };
                if bytes.get(pos) == Some(&b'\'') {
                    pos += 1;
                }
                if pos != bytes.len() || off_h > 23 || off_m > 59 {
                    return None;
                }
                mult * (off_h * 60 + off_m)
            }
            Some(_) => return None,
        };
        Self::new(year, month, day, hour, minute, second, utc_offset_minutes).ok()
    }
}

fn parse_digits(bytes: &[u8], start: usize, len: usize) -> Option<u32> {
    let slice = bytes.get(start..start.checked_add(len)?)?;
    let mut val = 0u32;
    for &b in slice {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(val)
}

/// Document-level metadata embedded in ISO 16684 XMP metadata and Catalog entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentMetadata {
    /// Human-readable document title (required for PDF/UA-2).
    pub title: Option<String>,
    /// Primary author / creator name.
    pub author: Option<String>,
    /// Short subject or description of the document.
    pub subject: Option<String>,
    /// Keywords list serialized into `pdf:Keywords`.
    pub keywords: Vec<String>,
    /// BCP 47 primary natural language tag (e.g., `"en-US"`; required for PDF/UA-2).
    pub language: String,
    /// Authoring tool recorded in `xmp:CreatorTool` (defaults to `"hotlatex"`).
    pub creator: String,
    /// Optional deterministic creation date (`xmp:CreateDate`).
    pub creation_date: Option<PdfDate>,
    /// Optional deterministic modification date (`xmp:ModifyDate`).
    pub mod_date: Option<PdfDate>,
}

impl Default for DocumentMetadata {
    fn default() -> Self {
        Self {
            title: None,
            author: None,
            subject: None,
            keywords: Vec::new(),
            language: "en-US".to_string(),
            creator: DEFAULT_CREATOR.to_string(),
            creation_date: None,
            mod_date: None,
        }
    }
}

impl DocumentMetadata {
    /// Returns `true` if any optional descriptive metadata field has been populated.
    #[must_use]
    pub fn has_descriptive_fields(&self) -> bool {
        self.title.as_deref().is_some_and(|s| !s.trim().is_empty())
            || self.author.as_deref().is_some_and(|s| !s.trim().is_empty())
            || self
                .subject
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || !self.keywords.is_empty()
            || self.creation_date.is_some()
            || self.mod_date.is_some()
    }

    fn keywords_text(&self) -> String {
        let keywords = self.keywords.iter().map(|keyword| keyword.trim());
        let keywords: Vec<&str> = keywords.filter(|keyword| !keyword.is_empty()).collect();
        keywords.join(", ")
    }

    fn creator_text(&self) -> &str {
        match self.creator.trim() {
            "" => DEFAULT_CREATOR,
            creator => creator,
        }
    }

    /// The same values as in the XMP metadata, for the information dictionary.
    pub(crate) fn info_texts(&self) -> InfoTexts {
        let mut texts = InfoTexts::default();
        if !self.has_descriptive_fields() {
            return texts;
        }
        texts.push("Title", self.title.as_deref());
        texts.push("Author", self.author.as_deref());
        texts.push("Subject", self.subject.as_deref());
        texts.push("Keywords", Some(&self.keywords_text()));
        texts.push("Creator", Some(self.creator_text()));
        texts.push("Producer", Some("hotlatex"));
        let dates = [
            ("CreationDate", self.creation_date),
            ("ModDate", self.mod_date),
        ];
        for (key, date) in dates {
            texts.push(key, date.map(|date| date.to_pdf_string()).as_deref());
        }
        texts
    }
}

/// Configuration controlling clean compaction, font subsetting, and standards compliance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportConfig {
    /// Target PDF compliance profile.
    pub profile: ExportProfile,
    /// Document metadata embedded into XMP / Catalog.
    pub metadata: DocumentMetadata,
    /// Deterministic 16-byte seed used for trailer `/ID` and XMP document UUID derivation.
    pub doc_seed: [u8; 16],
}

impl Default for ExportConfig {
    fn default() -> Self {
        Self {
            profile: ExportProfile::StandardPdf20,
            metadata: DocumentMetadata::default(),
            doc_seed: [0u8; 16],
        }
    }
}

impl ExportConfig {
    /// Fills in what the configuration leaves open from what the document says about itself.
    pub(crate) fn with_document_info(&self, info: &DocumentInfo) -> Self {
        let mut config = self.clone();
        let meta = &mut config.metadata;
        for (value, from_document) in [
            (&mut meta.title, &info.title),
            (&mut meta.author, &info.author),
            (&mut meta.subject, &info.subject),
        ] {
            if value.as_deref().is_none_or(|text| text.trim().is_empty()) {
                value.clone_from(from_document);
            }
        }
        if meta.keywords_text().is_empty() {
            meta.keywords = info.keywords.iter().cloned().collect();
        }
        if let Some(creator) = &info.creator
            && meta.creator_text() == DEFAULT_CREATOR
        {
            meta.creator.clone_from(creator);
        }
        if meta.creation_date.is_none() {
            meta.creation_date = info
                .creation_date
                .as_deref()
                .and_then(PdfDate::parse_pdf_string);
        }
        if meta.mod_date.is_none() {
            meta.mod_date = info.mod_date.as_deref().and_then(PdfDate::parse_pdf_string);
        }
        config
    }
}

/// Builds a deterministic, uncompressed, clear-text ISO 16684 XMP RDF/XML packet.
pub(crate) fn build_xmp_metadata(
    config: &ExportConfig,
    doc_info: &DocumentInfo,
    has_attachments: bool,
    doc_fingerprint: &[u8; 32],
) -> Vec<u8> {
    let meta = &config.metadata;
    let profile = config.profile;

    let mut xml = String::with_capacity(1536);
    xml.push_str("<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n");
    xml.push_str("<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n");
    xml.push_str("  <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n");
    xml.push_str("    <rdf:Description rdf:about=\"\"");
    xml.push_str(" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"");
    xml.push_str(" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"");
    xml.push_str(" xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\"");
    xml.push_str(" xmlns:xmpMM=\"http://ns.adobe.com/xap/1.0/mm/\"");
    if profile.is_pdf_a4() {
        xml.push_str(" xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\"");
    }
    if profile.is_pdf_ua2() {
        xml.push_str(" xmlns:pdfuaid=\"http://www.aiim.org/pdfua/ns/id/\"");
    }
    xml.push_str(">\n");

    if let Some(title) = meta
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        xml.push_str("      <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">");
        push_xml_escaped(&mut xml, title);
        xml.push_str("</rdf:li></rdf:Alt></dc:title>\n");
    }

    if let Some(author) = meta
        .author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        xml.push_str("      <dc:creator><rdf:Seq><rdf:li>");
        push_xml_escaped(&mut xml, author);
        xml.push_str("</rdf:li></rdf:Seq></dc:creator>\n");
    }

    if let Some(subject) = meta
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        xml.push_str("      <dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">");
        push_xml_escaped(&mut xml, subject);
        xml.push_str("</rdf:li></rdf:Alt></dc:description>\n");
    }

    let lang = meta.language.trim();
    if !lang.is_empty() {
        xml.push_str("      <dc:language><rdf:Bag><rdf:li>");
        push_xml_escaped(&mut xml, lang);
        xml.push_str("</rdf:li></rdf:Bag></dc:language>\n");
    }

    let keywords = meta.keywords_text();
    if !keywords.is_empty() {
        xml.push_str("      <pdf:Keywords>");
        push_xml_escaped(&mut xml, &keywords);
        xml.push_str("</pdf:Keywords>\n");
    }

    xml.push_str("      <xmp:CreatorTool>");
    push_xml_escaped(&mut xml, meta.creator_text());
    xml.push_str("</xmp:CreatorTool>\n");

    let producer = doc_info
        .producer
        .as_deref()
        .map(clean_text)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "hotlatex".to_string());
    xml.push_str("      <pdf:Producer>");
    push_xml_escaped(&mut xml, &producer);
    xml.push_str("</pdf:Producer>\n");

    if let Some(date) = meta.creation_date {
        let iso = date.to_iso8601();
        xml.push_str("      <xmp:CreateDate>");
        xml.push_str(&iso);
        xml.push_str("</xmp:CreateDate>\n");
    }
    if let Some(date) = meta.mod_date {
        let iso = date.to_iso8601();
        xml.push_str("      <xmp:ModifyDate>");
        xml.push_str(&iso);
        xml.push_str("</xmp:ModifyDate>\n");
    }

    let doc_uuid = derive_deterministic_uuid(b"hlx-pdf-inc:xmp-doc-id:v1", &config.doc_seed, &[]);
    let inst_uuid = derive_deterministic_uuid(
        b"hlx-pdf-inc:xmp-inst-id:v1",
        &config.doc_seed,
        doc_fingerprint,
    );
    let _ = writeln!(
        xml,
        "      <xmpMM:DocumentID>uuid:{doc_uuid}</xmpMM:DocumentID>"
    );
    let _ = writeln!(
        xml,
        "      <xmpMM:InstanceID>uuid:{inst_uuid}</xmpMM:InstanceID>"
    );

    if profile.is_pdf_a4() {
        xml.push_str("      <pdfaid:part>4</pdfaid:part>\n");
        xml.push_str("      <pdfaid:rev>2020</pdfaid:rev>\n");
        if has_attachments {
            xml.push_str("      <pdfaid:conformance>F</pdfaid:conformance>\n");
        }
    }
    if profile.is_pdf_ua2() {
        xml.push_str("      <pdfuaid:part>2</pdfuaid:part>\n");
        xml.push_str("      <pdfuaid:rev>2024</pdfuaid:rev>\n");
    }

    xml.push_str("    </rdf:Description>\n");
    xml.push_str("  </rdf:RDF>\n");
    xml.push_str("</x:xmpmeta>\n");
    xml.push_str("<?xpacket end=\"r\"?>");

    xml.into_bytes()
}

fn push_xml_escaped(out: &mut String, input: &str) {
    for ch in clean_text(input).chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
}

fn derive_deterministic_uuid(domain: &[u8], seed: &[u8; 16], extra: &[u8]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain);
    hasher.update(seed);
    hasher.update(extra);
    let digest = hasher.finalize();
    let mut b = [0u8; 16];
    b.copy_from_slice(&digest.as_bytes()[..16]);
    // Set RFC 4122 version 4 and variant bits deterministically.
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_days_that_do_not_exist_in_the_month() {
        assert!(PdfDate::new(2026, 2, 31, 0, 0, 0, 0).is_err());
        assert!(PdfDate::new(2026, 4, 31, 0, 0, 0, 0).is_err());
        assert!(PdfDate::new(2026, 2, 29, 0, 0, 0, 0).is_err());
        assert!(PdfDate::new(2100, 2, 29, 0, 0, 0, 0).is_err());
        assert!(PdfDate::new(2024, 2, 29, 0, 0, 0, 0).is_ok());
        assert!(PdfDate::new(2000, 2, 29, 0, 0, 0, 0).is_ok());
        assert!(PdfDate::new(2026, 4, 30, 0, 0, 0, 0).is_ok());
        assert!(PdfDate::new(2026, 12, 31, 0, 0, 0, 0).is_ok());
    }

    #[test]
    fn parses_pdf_date_strings_deterministically() {
        assert_eq!(
            PdfDate::parse_pdf_string("D:20260115123045Z"),
            PdfDate::utc(2026, 1, 15, 12, 30, 45).ok()
        );
        assert_eq!(
            PdfDate::parse_pdf_string("D:20261225143000-08'00'"),
            PdfDate::new(2026, 12, 25, 14, 30, 0, -480).ok()
        );
        assert_eq!(
            PdfDate::parse_pdf_string("D:20260304091500+05'30'"),
            PdfDate::new(2026, 3, 4, 9, 15, 0, 330).ok()
        );
        assert_eq!(
            PdfDate::parse_pdf_string("D:202607"),
            PdfDate::utc(2026, 7, 1, 0, 0, 0).ok()
        );
        assert_eq!(PdfDate::parse_pdf_string("not-a-date"), None);
        assert_eq!(PdfDate::parse_pdf_string("D:20260230000000Z"), None);
        assert_eq!(PdfDate::parse_pdf_string("D:20260101000000+25'00'"), None);
    }

    #[test]
    fn xmp_mirrors_doc_info_and_pdfa4f_conformance() {
        let doc_info = DocumentInfo {
            producer: Some("CustomTeX/2.0".to_string()),
            creation_date: Some("D:20260102030405Z".to_string()),
            mod_date: Some("D:20260203040506+02'00'".to_string()),
            ..DocumentInfo::default()
        };
        let cfg = ExportConfig {
            profile: ExportProfile::PdfA4,
            metadata: DocumentMetadata {
                title: Some("Report".to_string()),
                ..DocumentMetadata::default()
            },
            doc_seed: [7u8; 16],
        }
        .with_document_info(&doc_info);

        let xmp_plain =
            String::from_utf8(build_xmp_metadata(&cfg, &doc_info, false, &[1u8; 32])).unwrap();
        assert!(xmp_plain.contains("<pdf:Producer>CustomTeX/2.0</pdf:Producer>"));
        assert!(xmp_plain.contains("<xmp:CreateDate>2026-01-02T03:04:05Z</xmp:CreateDate>"));
        assert!(xmp_plain.contains("<xmp:ModifyDate>2026-02-03T04:05:06+02:00</xmp:ModifyDate>"));
        assert!(xmp_plain.contains("<pdfaid:part>4</pdfaid:part>"));
        assert!(xmp_plain.contains("<pdfaid:rev>2020</pdfaid:rev>"));
        assert!(!xmp_plain.contains("pdfaid:conformance"));

        let xmp_af =
            String::from_utf8(build_xmp_metadata(&cfg, &doc_info, true, &[1u8; 32])).unwrap();
        assert!(xmp_af.contains("<pdfaid:conformance>F</pdfaid:conformance>"));
    }

    #[test]
    fn ua2_and_a4f_exports_emit_struct_dests_and_pass_qpdf() {
        use crate::compactor::compact_export;
        use hlx_scene::{
            AssociatedFileRelationship, AttachedFile, DocumentScene, FileId, ItemId, LinkTarget,
            OutlineItem, PageScene, Rect, ResourceRegistry, SceneItem, SceneKind, Size, SpanId,
        };
        use std::collections::BTreeMap;
        use std::process::Command;

        let qpdf_check = |pdf: &[u8]| -> String {
            let path =
                std::env::temp_dir().join(format!("hlx-export-ua2-a4f-{}.pdf", std::process::id()));
            std::fs::write(&path, pdf).expect("write temp pdf");
            let check_out = Command::new("qpdf")
                .arg("--check")
                .arg(&path)
                .output()
                .expect("qpdf must be installed");
            let qdf_out = Command::new("qpdf")
                .args(["--qdf", "--object-streams=disable"])
                .arg(&path)
                .arg("-")
                .output()
                .expect("qpdf must be installed");
            let _ = std::fs::remove_file(&path);
            assert!(
                check_out.status.success(),
                "qpdf --check failed: {}",
                String::from_utf8_lossy(&check_out.stderr)
            );
            assert!(
                qdf_out.status.success(),
                "qpdf --qdf failed: {}",
                String::from_utf8_lossy(&qdf_out.stderr)
            );
            String::from_utf8_lossy(&qdf_out.stdout).into_owned()
        };

        let resources = ResourceRegistry::new();
        let size = Size::new(200.0, 300.0).unwrap();
        let rect = Rect::new(10.0, 10.0, 50.0, 20.0).unwrap();
        let link = SceneItem::new(
            ItemId::from_raw(1),
            rect,
            SpanId::new(FileId::from_raw(1), 1).unwrap(),
            None,
            SceneKind::LinkAnnotation(hlx_scene::LinkAnnotation {
                rect,
                target: LinkTarget::InternalPage {
                    page: 0,
                    y_pt: 20.0,
                },
                border: None,
            }),
        )
        .unwrap();
        let page = PageScene::new(0, size, vec![link], &resources).unwrap();
        let mut doc = DocumentScene::new(vec![page], resources).unwrap();
        doc.properties.info.title = Some("Accessible Spec".to_string());
        doc.properties.info.producer = Some("DocProducer/1.0".to_string());
        doc.properties.info.creation_date = Some("D:20260110080000Z".to_string());
        doc.properties.outline.push(OutlineItem {
            title: "Section 1".to_string(),
            target: Some(LinkTarget::InternalPage {
                page: 0,
                y_pt: 20.0,
            }),
            ..OutlineItem::default()
        });
        doc.properties.attachments.push(AttachedFile {
            name: "data.txt".to_string(),
            description: Some("Source data".to_string()),
            mime_type: Some("text/plain".to_string()),
            bytes: b"sample".to_vec(),
            pdfa_relationship: AssociatedFileRelationship::Data,
        });

        let cfg = ExportConfig {
            profile: ExportProfile::PdfA4AndUA2,
            ..ExportConfig::default()
        };
        let pdf = compact_export(
            &doc,
            &doc.resources,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &cfg,
        )
        .unwrap();
        let qdf = qpdf_check(&pdf);
        assert!(qdf.contains("<pdf:Producer>DocProducer/1.0</pdf:Producer>"));
        assert!(qdf.contains("<xmp:CreateDate>2026-01-10T08:00:00Z</xmp:CreateDate>"));
        assert!(qdf.contains("<pdfaid:conformance>F</pdfaid:conformance>"));
        assert!(qdf.contains("<pdfuaid:part>2</pdfuaid:part>"));
        assert!(qdf.contains("/S /GoTo"));
        assert!(qdf.contains("/SD ["));
    }
}
