//! The surface vocabulary: path-bearing tools, the directional capability
//! axis, and the family/member relation that lets a bare `path` or
//! `external` query fold over its two directions.

/// File tools that only read - never write - the filesystem.
pub const READ_ONLY_PATH_BEARING_TOOLS: [&str; 1] = ["read"];

/// The surface families that carry the read/write capability axis.
const DIRECTIONAL_FAMILIES: [&str; 3] = ["path", "external", "external_directory"];

/// The capability suffixes, in read/write order.
pub const CAPABILITY_SUFFIXES: [&str; 2] = ["_read", "_write"];

/// A filesystem effect an access can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Read,
    Write,
}

/// An effect attribution, including the fail-closed base case.
///
/// `Unproven` is not a third effect: it is the absence of a proof, and it
/// consults both directional surfaces, most-restrictive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttributedEffect {
    Proven(Effect),
    Unproven,
}

fn member_name(family: &str, suffix: &str) -> String {
    match family {
        "external_directory" => format!("external{suffix}"),
        _ => format!("{family}{suffix}"),
    }
}

/// The narrowest surface in `family` that an attributed effect names.
pub fn surface_for_effect(family: &str, effect: AttributedEffect) -> String {
    match effect {
        AttributedEffect::Proven(Effect::Read) => member_name(family, CAPABILITY_SUFFIXES[0]),
        AttributedEffect::Proven(Effect::Write) => member_name(family, CAPABILITY_SUFFIXES[1]),
        AttributedEffect::Unproven => family.to_string(),
    }
}

/// The narrowest surface in `family` that a tool's identity proves.
///
/// A read-only file tool proves a read, `write` proves a write, and everything
/// else - `edit` (which does both), an MCP tool, an extension tool - proves
/// nothing and reaches the bare family, whose members fold most-restrictive.
pub fn surface_for_tool(family: &str, tool: &str) -> String {
    if READ_ONLY_PATH_BEARING_TOOLS.contains(&tool) {
        return member_name(family, CAPABILITY_SUFFIXES[0]);
    }
    if tool == "write" {
        return member_name(family, CAPABILITY_SUFFIXES[1]);
    }
    family.to_string()
}

/// A family name's directional members, or `None` when `surface` is not a
/// family name (a directional member itself, or any non-path surface).
pub fn family_members(surface: &str) -> Option<(String, String)> {
    if !DIRECTIONAL_FAMILIES.contains(&surface) {
        return None;
    }
    let [read, write] = CAPABILITY_SUFFIXES;
    Some((member_name(surface, read), member_name(surface, write)))
}

/// Whether a surface name is the read member of its family.
pub fn is_read_surface(surface: &str) -> bool {
    surface.ends_with(CAPABILITY_SUFFIXES[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_identity_selects_the_narrowest_surface() {
        assert_eq!(surface_for_tool("path", "read"), "path_read");
        assert_eq!(surface_for_tool("path", "write"), "path_write");
        assert_eq!(surface_for_tool("path", "edit"), "path");
        assert_eq!(surface_for_tool("external", "read"), "external_read");
        assert_eq!(surface_for_tool("external", "write"), "external_write");
        assert_eq!(surface_for_tool("external", "mcp"), "external");
        assert_eq!(
            surface_for_tool("external_directory", "read"),
            "external_read"
        );
        assert_eq!(
            surface_for_tool("external_directory", "write"),
            "external_write"
        );
        assert_eq!(
            surface_for_tool("external_directory", "mcp"),
            "external_directory"
        );
    }

    #[test]
    fn families_expand_into_directional_members() {
        assert_eq!(
            family_members("path"),
            Some(("path_read".to_string(), "path_write".to_string()))
        );
        assert_eq!(
            family_members("external"),
            Some(("external_read".to_string(), "external_write".to_string()))
        );
        assert_eq!(
            family_members("external_directory"),
            Some(("external_read".to_string(), "external_write".to_string()))
        );
        assert_eq!(family_members("read"), None);
        assert_eq!(family_members("path_write"), None);
        assert_eq!(family_members("external_read"), None);
    }

    #[test]
    fn read_members_are_recognized() {
        assert!(is_read_surface("external_read"));
        assert!(is_read_surface("path_read"));
        assert!(!is_read_surface("external"));
        assert!(!is_read_surface("external_directory"));
        assert!(!is_read_surface("external_write"));
        assert!(!is_read_surface("read"));
    }
}
