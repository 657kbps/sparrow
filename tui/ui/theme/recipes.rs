#[derive(Clone, Copy)]
pub enum Role {
    Surface,
    User,
    Assistant,
    Thinking,
    ThinkingBorder,
    Compaction,
    Tool,
    ToolSuccess,
    ToolFailure,
    ToolName,
    ToolError,
    Input,
    Context,
    Model,
    Path,
    Notice,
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
    Code,
    Keyword,
    Function,
    String,
    Number,
    Type,
    Comment,
}

#[derive(Clone, Copy)]
pub enum Base {
    Foreground,
    Background,
    Ansi(u8),
    Inherit,
}

#[derive(Clone, Copy)]
pub struct Recipe {
    pub base: Base,
    pub lightness: f64,
}

impl Role {
    pub fn parent(self) -> Self {
        match self {
            Self::ThinkingBorder | Self::Compaction => Self::Thinking,
            Self::ToolSuccess | Self::ToolFailure => Self::Tool,
            Self::ToolName => Self::ToolSuccess,
            Self::ToolError => Self::ToolFailure,
            Self::Context | Self::Model => Self::Input,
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
            | Self::MarkdownCodeFence => Self::Assistant,
            Self::Keyword
            | Self::Function
            | Self::String
            | Self::Number
            | Self::Type
            | Self::Comment => Self::Code,
            _ => Self::Surface,
        }
    }

    pub fn recipe(self, foreground: bool) -> Recipe {
        use Base::*;
        let (base, lightness) = if foreground {
            match self {
                Self::Surface => (Foreground, 0.0),
                Self::Thinking | Self::Compaction => (Ansi(7), 0.0),
                Self::ToolName => (Ansi(2), 0.0),
                Self::ToolError => (Ansi(9), 0.0),
                Self::Context | Self::Model => (Foreground, -0.3),
                Self::Path => (Foreground, -0.5),
                Self::Notice => (Ansi(1), 0.0),
                Self::MarkdownHeading => (Ansi(12), 0.0),
                Self::MarkdownListMarker => (Ansi(5), 0.0),
                Self::MarkdownInlineCode => (Ansi(2), 0.0),
                Self::MarkdownLink => (Ansi(6), 0.0),
                Self::MarkdownQuote => (Ansi(7), 0.0),
                Self::MarkdownTableHeader => (Ansi(3), 0.0),
                Self::MarkdownRule => (Foreground, 0.0),
                Self::MarkdownCodeFence => (Ansi(8), 0.0),
                Self::Code => (Ansi(15), 0.0),
                Self::Keyword => (Ansi(3), 0.0),
                Self::Function => (Ansi(12), 0.0),
                Self::String => (Ansi(2), 0.0),
                Self::Number => (Ansi(13), 0.0),
                Self::Type => (Ansi(11), 0.0),
                Self::Comment => (Ansi(8), 0.0),
                _ => (Inherit, 0.0),
            }
        } else {
            match self {
                Self::Surface => (Background, 0.0),
                Self::User => (Background, 0.05),
                Self::Input => (Background, 0.1),
                Self::Tool => (Ansi(4), -0.7),
                Self::ToolSuccess => (Ansi(2), -0.7),
                Self::ToolFailure => (Ansi(1), -0.7),
                _ => (Inherit, 0.0),
            }
        };
        Recipe { base, lightness }
    }
}
