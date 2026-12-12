//! Project TOML settings, merged before explicit client settings. There is no
//! global file: settings for every project are the editor's to send.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{ParsedSettings, ServerSettings, SettingIssue, SettingProblem};

/// Conventional configuration locations shared by the server and CLI tools.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProjectConfiguration;

impl ProjectConfiguration {
    /// Distinctive project configuration file, also usable as an editor root marker.
    pub const FILE_NAME: &str = "M2LS.toml";

    /// Merges the root's project file and explicit editor settings, in that
    /// order. Arrays replace previous arrays; tables merge. A missing file is
    /// optional; read and parse failures become setting problems.
    pub fn load(root: Option<&Path>, client: &Value) -> ParsedSettings {
        let mut value = Value::Object(Default::default());
        let mut problems = Vec::new();
        if let Some(path) = root.map(|root| root.join(Self::FILE_NAME)) {
            match fs::read_to_string(&path) {
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                read => match read.map_err(|error| error.to_string()).and_then(|text| {
                    toml::from_str::<Value>(&text).map_err(|error| error.to_string())
                }) {
                    Ok(settings) => Self::merge(&mut value, ServerSettings::section(&settings)),
                    Err(reason) => problems.push(SettingProblem {
                        path: path.display().to_string(),
                        issue: SettingIssue::Invalid(reason),
                    }),
                },
            }
        }
        if !client.is_null() {
            Self::merge(&mut value, ServerSettings::section(client));
        }
        let mut parsed = ServerSettings::from_value(&value);
        problems.append(&mut parsed.problems);
        parsed.problems = problems;
        parsed
    }

    /// Nearest local project file for standalone tools, which have no editor
    /// workspace root. A file path searches from its containing directory.
    pub fn find_local(path: &Path) -> Option<PathBuf> {
        let directory = if path.is_dir() { path } else { path.parent()? };
        directory
            .ancestors()
            .map(|directory| directory.join(Self::FILE_NAME))
            .find(|candidate| candidate.is_file())
    }

    /// Recursive object overlay; scalar and list values replace the old value.
    pub fn merge(base: &mut Value, overlay: &Value) {
        if let (Some(base), Some(overlay)) = (base.as_object_mut(), overlay.as_object()) {
            for (key, value) in overlay {
                Self::merge(base.entry(key.clone()).or_insert(Value::Null), value);
            }
        } else {
            *base = overlay.clone();
        }
    }
}
