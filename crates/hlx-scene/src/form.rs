use hlx_span::SpanId;
use serde::{Deserialize, Serialize};

use crate::error::SceneError;
use crate::geometry::{Color, Rect};

/// PDF AcroForm field flag bits (ISO 32000-2 §12.7.3.1, §12.7.4).
pub const FF_READ_ONLY: u32 = 1 << 0;
pub const FF_REQUIRED: u32 = 1 << 1;
pub const FF_NO_EXPORT: u32 = 1 << 2;
pub const FF_MULTILINE: u32 = 1 << 12;
pub const FF_PASSWORD: u32 = 1 << 13;
pub const FF_PUSHBUTTON: u32 = 1 << 16;
pub const FF_COMBO: u32 = 1 << 17;
pub const FF_EDIT: u32 = 1 << 18;
pub const FF_MULTI_SELECT: u32 = 1 << 21;

/// Common flags shared across AcroForm fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FormFieldFlags {
    /// Field cannot be changed by the user (`/Ff` bit 1).
    pub read_only: bool,
    /// Field must have a value at export/submit time (`/Ff` bit 2).
    pub required: bool,
    /// Field is excluded from form submission (`/Ff` bit 3).
    pub no_export: bool,
}

impl FormFieldFlags {
    /// Computes the full PDF `/Ff` integer combining common flags with kind-specific flags.
    #[must_use]
    pub const fn to_pdf_ff(self, kind: &FormFieldKind) -> u32 {
        let mut ff = 0u32;
        if self.read_only {
            ff |= FF_READ_ONLY;
        }
        if self.required {
            ff |= FF_REQUIRED;
        }
        if self.no_export {
            ff |= FF_NO_EXPORT;
        }
        match kind {
            FormFieldKind::Text {
                multiline,
                password,
                ..
            } => {
                if *multiline {
                    ff |= FF_MULTILINE;
                }
                if *password {
                    ff |= FF_PASSWORD;
                }
            }
            FormFieldKind::CheckBox { .. } => {}
            FormFieldKind::Choice {
                editable,
                multi_select,
                combo,
                ..
            } => {
                if *combo {
                    ff |= FF_COMBO;
                }
                if *editable {
                    ff |= FF_EDIT;
                }
                if *multi_select {
                    ff |= FF_MULTI_SELECT;
                }
            }
            FormFieldKind::PushButton { .. } => {
                ff |= FF_PUSHBUTTON;
            }
        }
        ff
    }
}

/// Visual appearance properties used to generate `/AP /N` streams and `/MK` / `/DA` entries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FormFieldAppearance {
    /// Stroke color of the field border, or `None` for no border.
    pub border_color: Option<Color>,
    /// Border stroke width in points (`>= 0.0`).
    pub border_width_pt: f64,
    /// Background fill color of the field box, or `None` for transparent.
    pub fill_color: Option<Color>,
    /// Foreground color for text, checkmarks, and captions.
    pub text_color: Color,
    /// Font size in points (`0.0` means auto-size in viewers; default `10.0`).
    pub font_size_pt: f32,
}

impl Default for FormFieldAppearance {
    fn default() -> Self {
        Self {
            border_color: Some(Color::Gray(0.4)),
            border_width_pt: 0.75,
            fill_color: Some(Color::Gray(1.0)),
            text_color: Color::Gray(0.0),
            font_size_pt: 10.0,
        }
    }
}

impl FormFieldAppearance {
    /// Validates colors, border width, and font size.
    pub fn validate(&self) -> Result<(), SceneError> {
        if let Some(border) = &self.border_color {
            border.validate()?;
        }
        if !self.border_width_pt.is_finite() || self.border_width_pt < 0.0 {
            return Err(SceneError::InvalidGeometry {
                context: "FormFieldAppearance.border_width_pt",
                reason: "border width must be finite and non-negative",
            });
        }
        if let Some(fill) = &self.fill_color {
            fill.validate()?;
        }
        self.text_color.validate()?;
        if !self.font_size_pt.is_finite() || self.font_size_pt < 0.0 {
            return Err(SceneError::InvalidGeometry {
                context: "FormFieldAppearance.font_size_pt",
                reason: "font size must be finite and non-negative",
            });
        }
        Ok(())
    }
}

/// Interactive AcroForm field type corresponding to `hyperref` form macros.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FormFieldKind {
    /// Text entry field (`\TextField`, PDF `/FT /Tx`).
    Text {
        /// Allow multiple lines of text (`/Ff` bit 13).
        #[serde(default)]
        multiline: bool,
        /// Mask entered characters (`/Ff` bit 14).
        #[serde(default)]
        password: bool,
        /// Optional maximum character length (`/MaxLen`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_len: Option<u32>,
        /// Optional default text value (`/DV`, also used as initial `/V` when unset).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_value: Option<String>,
    },
    /// Toggle checkbox (`\CheckBox`, PDF `/FT /Btn`).
    CheckBox {
        /// Initial checked state (`/V` and `/AS`).
        #[serde(default)]
        checked: bool,
        /// PDF name used for the checked appearance state (default `"Yes"`).
        #[serde(default = "default_export_value")]
        export_value: String,
    },
    /// Combo dropdown or scrollable list box (`\ChoiceMenu`, PDF `/FT /Ch`).
    Choice {
        /// Selectable option strings (`/Opt`).
        options: Vec<String>,
        /// Currently selected option string (`/V` and `/DV`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected: Option<String>,
        /// Allow user-typed values not in `options` (`/Ff` bit 19).
        #[serde(default)]
        editable: bool,
        /// Allow selecting multiple options (`/Ff` bit 22).
        #[serde(default)]
        multi_select: bool,
        /// `true` for a dropdown combo box (`/Ff` bit 18), `false` for a list box.
        #[serde(default = "default_true")]
        combo: bool,
    },
    /// Stateless push button (`\PushButton`, PDF `/FT /Btn` with Pushbutton flag).
    PushButton {
        /// Optional label centered inside the button (`/MK /CA`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
    },
}

fn default_export_value() -> String {
    "Yes".to_owned()
}

const fn default_true() -> bool {
    true
}

impl FormFieldKind {
    /// Returns the PDF `/FT` field type name (`"Tx"`, `"Btn"`, or `"Ch"`).
    #[must_use]
    pub const fn pdf_ft_name(&self) -> &'static [u8] {
        match self {
            Self::Text { .. } => b"Tx",
            Self::CheckBox { .. } | Self::PushButton { .. } => b"Btn",
            Self::Choice { .. } => b"Ch",
        }
    }

    /// Validates kind-specific invariants.
    pub fn validate(&self) -> Result<(), SceneError> {
        match self {
            Self::Text { max_len, .. } => {
                if *max_len == Some(0) {
                    return Err(SceneError::InvalidMetadata {
                        context: "FormFieldKind::Text.max_len",
                        reason: "max_len must be greater than zero when specified",
                    });
                }
                Ok(())
            }
            Self::CheckBox { export_value, .. } => {
                if export_value.is_empty() || export_value == "Off" {
                    return Err(SceneError::InvalidMetadata {
                        context: "FormFieldKind::CheckBox.export_value",
                        reason: "export value must be non-empty and must not be \"Off\"",
                    });
                }
                Ok(())
            }
            Self::Choice { .. } | Self::PushButton { .. } => Ok(()),
        }
    }
}

/// Interactive PDF AcroForm widget field placed on a [`crate::PageScene`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormField {
    /// Partial field name (`/T`); must be non-empty.
    pub name: String,
    /// Bounding rectangle in top-left Y-down page coordinates (points).
    pub rect: Rect,
    /// Optional tooltip / alternate field name (`/TU`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
    /// Field kind and type-specific data.
    pub kind: FormFieldKind,
    /// Common field flags (`/Ff`).
    #[serde(default)]
    pub flags: FormFieldFlags,
    /// Visual appearance configuration for generated `/AP /N` streams.
    #[serde(default)]
    pub appearance: FormFieldAppearance,
    /// Source syntax node span from `hlx-span`.
    #[serde(default)]
    pub span: SpanId,
}

impl FormField {
    /// Validates field name, geometry, appearance, and kind-specific invariants.
    pub fn validate(&self) -> Result<(), SceneError> {
        if self.name.is_empty() {
            return Err(SceneError::InvalidMetadata {
                context: "FormField.name",
                reason: "form field name must not be empty",
            });
        }
        self.rect.validate()?;
        if self.rect.width <= 0.0 || self.rect.height <= 0.0 {
            return Err(SceneError::InvalidGeometry {
                context: "FormField.rect",
                reason: "form field rectangle width and height must be positive",
            });
        }
        self.appearance.validate()?;
        self.kind.validate()
    }
}
