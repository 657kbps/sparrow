use super::palette::Rgb;
use serde::{Deserialize, Deserializer, de};
use std::{collections::HashMap, io, path::Path};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    Surface,
    User,
    Assistant,
    Compaction,
    Tool,
    ToolName,
    ToolCommand,
    DiffAdded,
    DiffRemoved,
    Input,
    Context,
    ContextDetail,
    Model,
    Path,
    FullAccess,
    Notice,
    Selected,
    Accent,
    Warning,
    TaskSummary,
    Worked,
    InputSelection,
    TaskRunning,
    TaskCompleted,
    TaskFailed,
    TaskCancelled,
    TaskRunningSelected,
    TaskCompletedSelected,
    TaskFailedSelected,
    TaskCancelledSelected,
    MarkdownHeading,
    MarkdownStrong,
    MarkdownEmphasis,
    MarkdownListMarker,
    MarkdownInlineCode,
    MarkdownLink,
    MarkdownQuote,
    MarkdownTableHeader,
    MarkdownTableBorder,
    MarkdownRule,
    MarkdownCodeFence,
    MarkdownHeadingMeta,
    MarkdownMetadata,
    MarkdownHtml,
    MarkdownMathInline,
    MarkdownMathDisplay,
    MarkdownFootnoteRef,
    MarkdownFootnoteDef,
    MarkdownDefinitionTerm,
    MarkdownDefinitionDescription,
    MarkdownAlertNote,
    MarkdownAlertTip,
    MarkdownAlertImportant,
    MarkdownAlertWarning,
    MarkdownAlertCaution,
    MarkdownTableCell,
    MarkdownImageAlt,
    Code,
    Keyword,
    Function,
    String,
    Number,
    Type,
    Comment,
    Constant,
    Variable,
    Property,
    Operator,
    Punctuation,
    Escape,
    Builtin,
    Tag,
    Attribute,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Base {
    Foreground,
    Background,
    Ansi(u8),
    Inherit,
    Rgb(Rgb),
}

impl<'de> Deserialize<'de> for Base {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        match value.as_str() {
            "terminal.foreground" => Ok(Self::Foreground),
            "terminal.background" => Ok(Self::Background),
            "inherit" => Ok(Self::Inherit),
            _ => value
                .strip_prefix("ansi.")
                .filter(|index| {
                    !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit())
                })
                .and_then(|index| index.parse::<u8>().ok())
                .map(Self::Ansi)
                .ok_or_else(|| de::Error::custom(format!("invalid color base: {value}"))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Recipe {
    pub base: Base,
    /// Blend toward the opposite terminal channel (or the local background for text).
    pub mix: f64,
    pub contrast: f64,
}

impl<'de> Deserialize<'de> for Recipe {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Derived {
            base: Base,
            #[serde(default)]
            mix: f64,
            #[serde(default)]
            contrast: f64,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Input {
            Hex(String),
            Derived(Derived),
        }
        match Input::deserialize(deserializer)? {
            Input::Hex(hex) => {
                let digits = hex.strip_prefix('#').unwrap_or_default();
                if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(de::Error::custom("expected a #RRGGBB color"));
                }
                let rgb = u32::from_str_radix(digits, 16).map_err(de::Error::custom)?;
                Ok(Self {
                    base: Base::Rgb([(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8]),
                    mix: 0.0,
                    contrast: 0.0,
                })
            }
            Input::Derived(item) => {
                if !(0.0..=1.0).contains(&item.mix) {
                    return Err(de::Error::custom("mix must be between 0 and 1"));
                }
                if item.contrast != 0.0 && !(1.0..=21.0).contains(&item.contrast) {
                    return Err(de::Error::custom("contrast must be 0 or between 1 and 21"));
                }
                Ok(Self {
                    base: item.base,
                    mix: item.mix,
                    contrast: item.contrast,
                })
            }
        }
    }
}

#[derive(Deserialize)]
struct Channels {
    foreground: Recipe,
    background: Recipe,
}

/// Explicit modes supply fallback colors only when OSC replies are unavailable.
#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    #[default]
    Auto,
    Light,
    Dark,
}

#[derive(Deserialize)]
pub struct Recipes {
    algorithm: String,
    pub mode: Mode,
    colors: HashMap<Role, Channels>,
}

impl Default for Recipes {
    fn default() -> Self {
        Self::merged("{}").expect("embedded theme must be valid")
    }
}

impl Recipes {
    pub fn load(path: &Path) -> io::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(content) => Self::merged(&content).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {error}", path.display()),
                )
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(io::Error::new(
                error.kind(),
                format!("{}: {error}", path.display()),
            )),
        }
    }

    /// Merge objects recursively; scalar values (including hex colors) replace
    /// the entire default at that location. Validate the complete result.
    pub fn merged(overrides: &str) -> Result<Self, serde_json::Error> {
        fn merge(default: &mut serde_json::Value, overrides: serde_json::Value) {
            match (default, overrides) {
                (serde_json::Value::Object(default), serde_json::Value::Object(overrides)) => {
                    for (key, value) in overrides {
                        merge(default.entry(key).or_insert(serde_json::Value::Null), value);
                    }
                }
                (default, overrides) => *default = overrides,
            }
        }
        let overrides: serde_json::Value = serde_json::from_str(overrides)?;
        // Serde accepts structs as arrays too; replacing the root would bypass
        // the default role map and let missing roles panic during resolution.
        if !overrides.is_object() {
            return Err(de::Error::custom("theme overrides must be an object"));
        }
        let mut value = serde_json::from_str(include_str!("colors.json"))?;
        merge(&mut value, overrides);
        // Unknown roles are configuration keys too; discard their entire value
        // before deserializing so even an unfamiliar role format is harmless.
        if let Some(colors) = value
            .get_mut("colors")
            .and_then(serde_json::Value::as_object_mut)
        {
            colors.retain(|name, _| {
                serde_json::from_value::<Role>(serde_json::Value::String(name.clone())).is_ok()
            });
        }
        let recipes: Self = serde_json::from_value(value)?;
        if recipes.algorithm != "terminal-relative-v1" {
            return Err(de::Error::custom("unsupported theme algorithm"));
        }
        // Surface is the inheritance root. Allowing it to inherit would recurse forever.
        for foreground in [true, false] {
            if matches!(
                recipes.recipe(Role::Surface, foreground).base,
                Base::Inherit
            ) {
                return Err(de::Error::custom("surface colors cannot inherit"));
            }
        }
        Ok(recipes)
    }

    pub fn roles(&self) -> impl Iterator<Item = Role> + '_ {
        self.colors.keys().copied()
    }

    pub fn recipe(&self, role: Role, foreground: bool) -> Recipe {
        let channels = &self.colors[&role];
        if foreground {
            channels.foreground
        } else {
            channels.background
        }
    }
}

impl Role {
    pub fn parent(self) -> Self {
        match self {
            Self::ToolName | Self::ToolCommand | Self::DiffAdded | Self::DiffRemoved => Self::Tool,
            Self::Context
            | Self::ContextDetail
            | Self::Model
            | Self::InputSelection
            | Self::TaskRunning
            | Self::TaskCompleted
            | Self::TaskFailed
            | Self::TaskCancelled => Self::Input,
            Self::TaskRunningSelected
            | Self::TaskCompletedSelected
            | Self::TaskFailedSelected
            | Self::TaskCancelledSelected => Self::Selected,
            Self::Code
            | Self::MarkdownHeading
            | Self::MarkdownStrong
            | Self::MarkdownEmphasis
            | Self::MarkdownListMarker
            | Self::MarkdownInlineCode
            | Self::MarkdownLink
            | Self::MarkdownQuote
            | Self::MarkdownTableHeader
            | Self::MarkdownTableBorder
            | Self::MarkdownRule
            | Self::MarkdownCodeFence
            | Self::MarkdownHeadingMeta
            | Self::MarkdownMetadata
            | Self::MarkdownHtml
            | Self::MarkdownMathInline
            | Self::MarkdownMathDisplay
            | Self::MarkdownFootnoteRef
            | Self::MarkdownFootnoteDef
            | Self::MarkdownDefinitionTerm
            | Self::MarkdownDefinitionDescription
            | Self::MarkdownAlertNote
            | Self::MarkdownAlertTip
            | Self::MarkdownAlertImportant
            | Self::MarkdownAlertWarning
            | Self::MarkdownAlertCaution
            | Self::MarkdownTableCell
            | Self::MarkdownImageAlt => Self::Assistant,
            Self::Keyword
            | Self::Function
            | Self::String
            | Self::Number
            | Self::Type
            | Self::Comment
            | Self::Constant
            | Self::Variable
            | Self::Property
            | Self::Operator
            | Self::Punctuation
            | Self::Escape
            | Self::Builtin
            | Self::Tag
            | Self::Attribute => Self::Code,
            _ => Self::Surface,
        }
    }
}
