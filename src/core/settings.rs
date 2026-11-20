//! Transport-independent model and reasoning selectors.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelChoice {
    pub id: String,
    pub name: String,
    pub provider: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSettings {
    pub models: Vec<ModelChoice>,
    pub current_model: String,
    pub thinking_levels: Vec<String>,
    pub thinking_labels: std::collections::BTreeMap<String, String>,
    pub current_thinking: String,
    pub(crate) permission_mode: super::PermissionMode,
}

/// Invalid selector input, distinct from persistence/lifecycle failures.
#[derive(Debug)]
pub struct InvalidSetting(pub &'static str);
impl std::fmt::Display for InvalidSetting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for InvalidSetting {}
