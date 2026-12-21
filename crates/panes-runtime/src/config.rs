//! Persistent configuration loading for panes.
//!
//! Configuration is a TOML file with three optional sections:
//!
//! ```toml
//! [layout]
//! gap = 8.0
//! horizontal-split = 0.5
//!
//! [hotkeys]
//! left-half = "Control+Alt+ArrowLeft" # rebind by command id
//! center-half = ""                    # empty string unbinds
//!
//! [commands]
//! disabled = ["top-left"]             # hidden from menu and hotkeys
//!
//! [general]
//! launch-at-login = false
//! ```
//!
//! Parse failures fall back to built-in defaults with a hard error; invalid
//! individual values fall back per field and are reported as [`ConfigIssue`]s
//! so one bad value never takes the whole app down.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use global_hotkey::hotkey::HotKey;
use panes_core::{Command, LayoutConfig};
use panes_platform::{HotkeyBinding, MenuEntry, default_hotkey_bindings, default_menu_entries};
use serde::Deserialize;

/// Fully resolved application configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct AppConfig {
    pub launch_at_login: bool,
    pub layout: LayoutConfig,
    pub menu_entries: Vec<MenuEntry>,
    pub hotkey_bindings: Vec<HotkeyBinding>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            launch_at_login: false,
            layout: LayoutConfig::default(),
            menu_entries: default_menu_entries(),
            hotkey_bindings: default_hotkey_bindings(),
        }
    }
}

/// Non-fatal problem found while resolving a config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigIssue {
    InvalidValue {
        field: &'static str,
        message: String,
    },
    UnknownCommand {
        section: &'static str,
        id: String,
    },
    DisabledCommandBound {
        id: String,
    },
    InvalidAccelerator {
        id: String,
        accelerator: String,
        message: String,
    },
    DuplicateAccelerator {
        accelerator: String,
        kept: Command,
        dropped: Command,
    },
}

impl fmt::Display for ConfigIssue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidValue { field, message } => {
                write!(formatter, "{field}: {message}; using the default value")
            }
            Self::UnknownCommand { section, id } => {
                write!(formatter, "{section}: unknown command id {id:?}; ignored")
            }
            Self::DisabledCommandBound { id } => {
                write!(
                    formatter,
                    "hotkeys: {id:?} is bound but listed in commands.disabled; the hotkey is dropped"
                )
            }
            Self::InvalidAccelerator {
                id,
                accelerator,
                message,
            } => {
                write!(
                    formatter,
                    "hotkeys: invalid accelerator {accelerator:?} for {id:?}: {message}; ignoring the override"
                )
            }
            Self::DuplicateAccelerator {
                accelerator,
                kept,
                dropped,
            } => {
                write!(
                    formatter,
                    "hotkeys: {accelerator:?} is bound to both {} and {}; keeping {}",
                    kept.label(),
                    dropped.label(),
                    kept.label()
                )
            }
        }
    }
}

/// Fatal problem that prevents using a config file at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Read { path: PathBuf, message: String },
    Parse { path: PathBuf, message: String },
    Write { path: PathBuf, message: String },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, message } => {
                write!(formatter, "failed to read {}: {message}", path.display())
            }
            Self::Parse { path, message } => {
                write!(formatter, "invalid config {}: {message}", path.display())
            }
            Self::Write { path, message } => {
                write!(formatter, "failed to write {}: {message}", path.display())
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// Result of [`load`]: always usable, with any problems attached.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigLoad {
    pub config: AppConfig,
    pub issues: Vec<ConfigIssue>,
    pub error: Option<ConfigError>,
    pub path: Option<PathBuf>,
}

impl ConfigLoad {
    pub fn login_preference(&self) -> Option<bool> {
        (self.error.is_none() && self.path.is_some()).then_some(self.config.launch_at_login)
    }
}

/// Platform config file location, e.g. `~/Library/Application
/// Support/panes/config.toml` on macOS or `%APPDATA%\panes\config.toml` on
/// Windows.
#[must_use]
pub fn default_config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|directory| directory.join("panes").join("config.toml"))
}

/// Load the config from the default platform path, falling back to built-in
/// defaults on any fatal error. Never panics and never fails.
#[must_use]
pub fn load() -> ConfigLoad {
    let Some(path) = default_config_path() else {
        return ConfigLoad {
            config: AppConfig::default(),
            issues: Vec::new(),
            error: None,
            path: None,
        };
    };

    load_at(path)
}

fn load_at(path: PathBuf) -> ConfigLoad {
    match load_from_path(&path) {
        Ok((config, issues)) => ConfigLoad {
            config,
            issues,
            error: None,
            path: Some(path),
        },
        Err(error) => ConfigLoad {
            config: AppConfig::default(),
            issues: Vec::new(),
            error: Some(error),
            path: Some(path),
        },
    }
}

/// Load a config file from an explicit path. A missing file is not an error
/// and produces the built-in defaults.
pub fn load_from_path(path: &Path) -> Result<(AppConfig, Vec<ConfigIssue>), ConfigError> {
    let source = match std::fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((AppConfig::default(), Vec::new()));
        }
        Err(error) => {
            return Err(ConfigError::Read {
                path: path.to_path_buf(),
                message: error.to_string(),
            });
        }
    };

    parse(&source).map_err(|message| ConfigError::Parse {
        path: path.to_path_buf(),
        message,
    })
}

/// Persist the launch-at-login preference while preserving unrelated TOML
/// sections and comments.
pub fn save_launch_at_login(path: &Path, enabled: bool) -> Result<(), ConfigError> {
    edit_config(path, |document| {
        section(document, "general")?.insert("launch-at-login", toml_edit::value(enabled));
        Ok(())
    })
}

/// Save one shortcut without overwriting unrelated edits. An empty shortcut unbinds it.
pub fn save_hotkey(path: &Path, command: Command, shortcut: &str) -> Result<(), ConfigError> {
    edit_config(path, |document| {
        let hotkeys = section(document, "hotkeys")?;
        let defaults = default_hotkey_bindings();
        let default = defaults
            .iter()
            .find(|binding| binding.command == command)
            .map_or("", |binding| binding.accelerator.as_str());
        if shortcut == default {
            // Follow future changes to the platform default after a reset.
            hotkeys.remove(command.id());
        } else {
            hotkeys.insert(command.id(), toml_edit::value(shortcut));
        }
        let (config, issues) = parse(&document.to_string())?;
        for issue in issues {
            match &issue {
                ConfigIssue::DuplicateAccelerator { kept, dropped, .. }
                    if [*kept, *dropped].contains(&command) =>
                {
                    return Err(issue.to_string());
                }
                ConfigIssue::InvalidAccelerator { id, .. } if id == command.id() => {
                    return Err(issue.to_string());
                }
                _ => {}
            }
        }
        if !config.menu_entries.iter().any(|entry| {
            entry.command == command && entry.accelerator.as_deref().unwrap_or_default() == shortcut
        }) {
            return Err("This command is disabled or its shortcut is invalid.".into());
        }
        Ok(())
    })
}

fn section<'a>(
    document: &'a mut toml_edit::DocumentMut,
    key: &str,
) -> Result<&'a mut dyn toml_edit::TableLike, String> {
    if document.get(key).is_none() {
        document[key] = toml_edit::Item::Table(toml_edit::Table::new());
    }
    document[key]
        .as_table_like_mut()
        .ok_or_else(|| format!("{key} must be a table"))
}

fn edit_config(
    path: &Path,
    edit: impl FnOnce(&mut toml_edit::DocumentMut) -> Result<(), String>,
) -> Result<(), ConfigError> {
    let source = match std::fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(ConfigError::Read {
                path: path.to_path_buf(),
                message: error.to_string(),
            });
        }
    };
    // A syntactically valid but unsupported file would fail on the next launch.
    // Return an error so the caller can roll back the native registration.
    toml::from_str::<ConfigFile>(&source).map_err(|error| ConfigError::Parse {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    let mut document =
        source
            .parse::<toml_edit::DocumentMut>()
            .map_err(|error| ConfigError::Parse {
                path: path.to_path_buf(),
                message: error.to_string(),
            })?;
    edit(&mut document).map_err(|message| ConfigError::Parse {
        path: path.to_owned(),
        message,
    })?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| ConfigError::Write {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
    }
    atomic_write(path, document.to_string().as_bytes()).map_err(|error| ConfigError::Write {
        path: path.to_path_buf(),
        message: error.to_string(),
    })
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    // Update a linked config at its destination, preserving the link itself.
    let target = if path.is_symlink() {
        path.canonicalize()?
    } else {
        path.to_owned()
    };
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    if let Ok(metadata) = target.metadata() {
        if metadata.permissions().readonly() {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        file.as_file().set_permissions(metadata.permissions())?;
    }
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(target).map_err(|error| error.error)?;
    Ok(())
}

/// Parse and resolve config file contents. Returns the resolved config plus
/// non-fatal issues, or an error message when the TOML itself is invalid.
pub fn parse(source: &str) -> Result<(AppConfig, Vec<ConfigIssue>), String> {
    let file: ConfigFile = toml::from_str(source).map_err(|error| error.to_string())?;
    Ok(resolve(file))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct ConfigFile {
    #[serde(default)]
    general: GeneralSection,
    #[serde(default)]
    layout: LayoutSection,
    #[serde(default)]
    hotkeys: BTreeMap<String, String>,
    #[serde(default)]
    commands: CommandsSection,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct GeneralSection {
    #[serde(default)]
    launch_at_login: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct LayoutSection {
    gap: Option<f64>,
    horizontal_split: Option<f64>,
    vertical_split: Option<f64>,
    almost_maximize_width: Option<f64>,
    almost_maximize_height: Option<f64>,
    resize_step: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct CommandsSection {
    #[serde(default)]
    disabled: Vec<String>,
}

fn resolve(file: ConfigFile) -> (AppConfig, Vec<ConfigIssue>) {
    let mut issues = Vec::new();

    let layout = resolve_layout(&file.layout, &mut issues);
    let disabled = resolve_disabled(&file.commands, &mut issues);
    let hotkey_bindings = resolve_hotkeys(&file.hotkeys, &disabled, &mut issues);

    let accelerators: HashMap<Command, String> = hotkey_bindings
        .iter()
        .map(|binding| (binding.command, binding.accelerator.clone()))
        .collect();
    let menu_entries = Command::ALL
        .iter()
        .copied()
        .filter(|command| !disabled.contains(command))
        .map(|command| MenuEntry {
            command,
            label: command.label().to_owned(),
            accelerator: accelerators.get(&command).cloned(),
        })
        .collect();

    (
        AppConfig {
            launch_at_login: file.general.launch_at_login,
            layout,
            menu_entries,
            hotkey_bindings,
        },
        issues,
    )
}

fn resolve_layout(section: &LayoutSection, issues: &mut Vec<ConfigIssue>) -> LayoutConfig {
    let defaults = LayoutConfig::default();

    LayoutConfig {
        gap: validated(
            section.gap,
            defaults.gap,
            "layout.gap",
            |value| value.is_finite() && value >= 0.0,
            "must be a finite number of at least 0",
            issues,
        ),
        horizontal_split: validated_fraction(
            section.horizontal_split,
            defaults.horizontal_split,
            "layout.horizontal-split",
            issues,
        ),
        vertical_split: validated_fraction(
            section.vertical_split,
            defaults.vertical_split,
            "layout.vertical-split",
            issues,
        ),
        almost_maximize_width: validated_fraction(
            section.almost_maximize_width,
            defaults.almost_maximize_width,
            "layout.almost-maximize-width",
            issues,
        ),
        almost_maximize_height: validated_fraction(
            section.almost_maximize_height,
            defaults.almost_maximize_height,
            "layout.almost-maximize-height",
            issues,
        ),
        resize_step: validated(
            section.resize_step,
            defaults.resize_step,
            "layout.resize-step",
            |value| value.is_finite() && value >= 1.0,
            "must be a finite number of at least 1",
            issues,
        ),
    }
}

fn validated(
    value: Option<f64>,
    default: f64,
    field: &'static str,
    is_valid: impl Fn(f64) -> bool,
    requirement: &str,
    issues: &mut Vec<ConfigIssue>,
) -> f64 {
    match value {
        None => default,
        Some(value) if is_valid(value) => value,
        Some(value) => {
            issues.push(ConfigIssue::InvalidValue {
                field,
                message: format!("{value} {requirement}"),
            });
            default
        }
    }
}

fn validated_fraction(
    value: Option<f64>,
    default: f64,
    field: &'static str,
    issues: &mut Vec<ConfigIssue>,
) -> f64 {
    validated(
        value,
        default,
        field,
        |value| value.is_finite() && value > 0.0 && value < 1.0,
        "must be a number strictly between 0 and 1",
        issues,
    )
}

fn resolve_disabled(section: &CommandsSection, issues: &mut Vec<ConfigIssue>) -> HashSet<Command> {
    let mut disabled = HashSet::new();

    for id in &section.disabled {
        match Command::from_id(id) {
            Some(command) => {
                disabled.insert(command);
            }
            None => issues.push(ConfigIssue::UnknownCommand {
                section: "commands.disabled",
                id: id.clone(),
            }),
        }
    }

    disabled
}

fn resolve_hotkeys(
    overrides: &BTreeMap<String, String>,
    disabled: &HashSet<Command>,
    issues: &mut Vec<ConfigIssue>,
) -> Vec<HotkeyBinding> {
    let mut accelerators: HashMap<Command, String> = default_hotkey_bindings()
        .into_iter()
        .map(|binding| (binding.command, binding.accelerator))
        .collect();

    for (id, accelerator) in overrides {
        let Some(command) = Command::from_id(id) else {
            issues.push(ConfigIssue::UnknownCommand {
                section: "hotkeys",
                id: id.clone(),
            });
            continue;
        };

        if accelerator.trim().is_empty() {
            accelerators.remove(&command);
            continue;
        }

        if disabled.contains(&command) {
            issues.push(ConfigIssue::DisabledCommandBound { id: id.clone() });
            continue;
        }

        if let Err(error) = accelerator.parse::<HotKey>() {
            issues.push(ConfigIssue::InvalidAccelerator {
                id: id.clone(),
                accelerator: accelerator.clone(),
                message: error.to_string(),
            });
            continue;
        }

        accelerators.insert(command, accelerator.clone());
    }

    let mut bindings = Vec::new();
    let mut seen: HashMap<HotKey, Command> = HashMap::new();

    for &command in Command::ALL {
        if disabled.contains(&command) {
            continue;
        }
        let Some(accelerator) = accelerators.get(&command) else {
            continue;
        };
        let parsed = accelerator
            .parse::<HotKey>()
            .expect("default and overridden hotkeys are validated before resolution");

        if let Some(&kept) = seen.get(&parsed) {
            issues.push(ConfigIssue::DuplicateAccelerator {
                accelerator: accelerator.clone(),
                kept,
                dropped: command,
            });
            continue;
        }

        seen.insert(parsed, command);
        bindings.push(HotkeyBinding {
            command,
            accelerator: accelerator.clone(),
        });
    }

    bindings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(source: &str) -> (AppConfig, Vec<ConfigIssue>) {
        parse(source).expect("config should parse")
    }

    fn menu_accelerator_for(config: &AppConfig, command: Command) -> Option<&str> {
        config
            .menu_entries
            .iter()
            .find(|entry| entry.command == command)
            .and_then(|entry| entry.accelerator.as_deref())
    }

    fn accelerator_for(config: &AppConfig, command: Command) -> Option<&str> {
        config
            .hotkey_bindings
            .iter()
            .find(|binding| binding.command == command)
            .map(|binding| binding.accelerator.as_str())
    }

    fn default_accelerator(command: Command) -> String {
        default_hotkey_bindings()
            .into_iter()
            .find(|binding| binding.command == command)
            .expect("test command should have a default hotkey")
            .accelerator
    }

    #[test]
    fn shortcut_edits_round_trip_and_reject_conflicts_without_overwriting_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = "# keep\n[layout]\ngap = 8.0\n";
        std::fs::write(&path, original).unwrap();
        save_hotkey(&path, Command::LeftHalf, "Control+Shift+F12").unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.starts_with(original));
        assert!(save_hotkey(&path, Command::RightHalf, "Ctrl+Shift+F12").is_err());
        assert!(save_hotkey(&path, Command::LeftHalf, "bad key").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
        save_hotkey(&path, Command::LeftHalf, "").unwrap();
        let (config, issues) = load_from_path(&path).unwrap();
        assert!(issues.is_empty());
        assert!(
            !config
                .hotkey_bindings
                .iter()
                .any(|b| b.command == Command::LeftHalf)
        );
        save_hotkey(&path, Command::LeftHalf, "Control+Alt+ArrowLeft").unwrap();
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("left-half")
        );
        assert_eq!(
            load_from_path(&path).unwrap().0.hotkey_bindings,
            default_hotkey_bindings()
        );
    }

    #[test]
    fn clearing_a_custom_binding_for_an_unbound_command_restores_its_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        save_hotkey(&path, Command::CenterHalf, "Control+Shift+KeyZ").unwrap();
        save_hotkey(&path, Command::CenterHalf, "").unwrap();
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("center-half")
        );
    }

    #[test]
    fn empty_source_produces_defaults() {
        let (config, issues) = parsed("");

        assert_eq!(config, AppConfig::default());
        assert_eq!(issues, Vec::new());
    }

    #[test]
    fn launch_at_login_can_be_enabled_in_general_settings() {
        let (config, issues) = parsed("[general]\nlaunch-at-login = true\n");

        assert!(config.launch_at_login);
        assert_eq!(issues, Vec::new());
    }

    #[test]
    fn layout_values_override_defaults_individually() {
        let (config, issues) = parsed(
            "[layout]\n\
             gap = 8.0\n\
             horizontal-split = 0.6\n",
        );

        assert_eq!(issues, Vec::new());
        assert_eq!(config.layout.gap, 8.0);
        assert_eq!(config.layout.horizontal_split, 0.6);
        assert_eq!(config.layout.vertical_split, 0.5);
        assert_eq!(config.layout.resize_step, 30.0);
    }

    #[test]
    fn invalid_layout_values_fall_back_per_field() {
        let (config, issues) = parsed(
            "[layout]\n\
             gap = -5.0\n\
             horizontal-split = 1.5\n\
             vertical-split = 0.4\n\
             resize-step = 0.0\n",
        );

        assert_eq!(config.layout.gap, 0.0);
        assert_eq!(config.layout.horizontal_split, 0.5);
        assert_eq!(config.layout.vertical_split, 0.4);
        assert_eq!(config.layout.resize_step, 30.0);

        let fields: Vec<&str> = issues
            .iter()
            .map(|issue| match issue {
                ConfigIssue::InvalidValue { field, .. } => *field,
                other => panic!("unexpected issue {other:?}"),
            })
            .collect();
        assert_eq!(
            fields,
            [
                "layout.gap",
                "layout.horizontal-split",
                "layout.resize-step"
            ]
        );
    }

    #[test]
    fn non_finite_layout_values_are_rejected() {
        let (config, issues) = parsed("[layout]\ngap = inf\n");

        assert_eq!(config.layout.gap, 0.0);
        assert_eq!(issues.len(), 1);
    }

    #[test]
    fn hotkeys_can_be_rebound_by_command_id() {
        let (config, issues) = parsed("[hotkeys]\nmaximize = \"Control+Shift+M\"\n");

        assert_eq!(issues, Vec::new());
        assert_eq!(
            accelerator_for(&config, Command::Maximize),
            Some("Control+Shift+M")
        );
        let default_left = default_accelerator(Command::LeftHalf);
        assert_eq!(
            accelerator_for(&config, Command::LeftHalf),
            Some(default_left.as_str())
        );
        assert_eq!(
            menu_accelerator_for(&config, Command::Maximize),
            Some("Control+Shift+M")
        );
    }

    #[test]
    fn empty_accelerator_unbinds_a_command() {
        let (config, issues) = parsed("[hotkeys]\nmaximize = \"\"\n");

        assert_eq!(issues, Vec::new());
        assert_eq!(accelerator_for(&config, Command::Maximize), None);
        assert_eq!(menu_accelerator_for(&config, Command::Maximize), None);
        assert!(
            config
                .menu_entries
                .iter()
                .any(|entry| entry.command == Command::Maximize)
        );
    }

    #[test]
    fn invalid_accelerator_reports_an_issue_and_keeps_the_default() {
        let (config, issues) = parsed("[hotkeys]\nmaximize = \"Control+NotAKey\"\n");

        assert!(matches!(
            issues.as_slice(),
            [ConfigIssue::InvalidAccelerator {
                id,
                accelerator,
                message,
            }] if id == "maximize"
                && accelerator == "Control+NotAKey"
                && message.contains("NotAKey")
        ));
        let default = default_accelerator(Command::Maximize);
        assert_eq!(
            accelerator_for(&config, Command::Maximize),
            Some(default.as_str())
        );
        assert_eq!(
            menu_accelerator_for(&config, Command::Maximize),
            Some(default.as_str())
        );
    }

    #[test]
    fn invalid_accelerator_leaves_a_command_without_a_default_unbound() {
        let (config, issues) = parsed("[hotkeys]\ncenter-half = \"Control+NotAKey\"\n");

        assert!(matches!(
            issues.as_slice(),
            [ConfigIssue::InvalidAccelerator { id, .. }] if id == "center-half"
        ));
        assert!(issues[0].to_string().contains("ignoring the override"));
        assert_eq!(accelerator_for(&config, Command::CenterHalf), None);
        assert_eq!(menu_accelerator_for(&config, Command::CenterHalf), None);
    }

    #[test]
    fn unknown_hotkey_command_ids_are_reported_and_skipped() {
        let (config, issues) = parsed(
            "[hotkeys]\n\
             maximise = \"Control+Shift+M\"\n\
             center = \"Control+Shift+C\"\n",
        );

        assert_eq!(
            issues,
            [ConfigIssue::UnknownCommand {
                section: "hotkeys",
                id: "maximise".to_owned(),
            }]
        );
        assert_eq!(
            accelerator_for(&config, Command::Center),
            Some("Control+Shift+C")
        );
    }

    #[test]
    fn disabled_commands_are_removed_from_menu_and_hotkeys() {
        let (config, issues) = parsed("[commands]\ndisabled = [\"top-left\", \"top-right\"]\n");

        assert_eq!(issues, Vec::new());
        assert!(
            !config
                .menu_entries
                .iter()
                .any(|entry| entry.command == Command::TopLeft)
        );
        assert_eq!(accelerator_for(&config, Command::TopLeft), None);
        assert_eq!(accelerator_for(&config, Command::TopRight), None);
        assert_eq!(config.menu_entries.len(), Command::ALL.len() - 2);
    }

    #[test]
    fn binding_a_disabled_command_is_reported() {
        let (config, issues) = parsed(
            "[hotkeys]\n\
             top-left = \"Control+Shift+U\"\n\
             \n\
             [commands]\n\
             disabled = [\"top-left\"]\n",
        );

        assert_eq!(
            issues,
            [ConfigIssue::DisabledCommandBound {
                id: "top-left".to_owned(),
            }]
        );
        assert_eq!(accelerator_for(&config, Command::TopLeft), None);
    }

    #[test]
    fn unbinding_a_disabled_command_is_silent() {
        let (config, issues) = parsed(
            "[hotkeys]\n\
             top-left = \"\"\n\
             \n\
             [commands]\n\
             disabled = [\"top-left\"]\n",
        );

        assert_eq!(issues, Vec::new());
        assert_eq!(accelerator_for(&config, Command::TopLeft), None);
    }

    #[test]
    fn unknown_disabled_ids_are_reported() {
        let (_, issues) = parsed("[commands]\ndisabled = [\"not-a-command\"]\n");

        assert_eq!(
            issues,
            [ConfigIssue::UnknownCommand {
                section: "commands.disabled",
                id: "not-a-command".to_owned(),
            }]
        );
    }

    #[test]
    fn duplicate_accelerators_keep_the_first_command() {
        let center_accelerator = default_accelerator(Command::Center);
        let (config, issues) = parsed(&format!("[hotkeys]\nmaximize = \"{center_accelerator}\"\n"));

        // Maximize precedes Center in Command::ALL order, so it keeps the
        // accelerator that Center otherwise receives by default.
        assert_eq!(
            issues,
            [ConfigIssue::DuplicateAccelerator {
                accelerator: center_accelerator.clone(),
                kept: Command::Maximize,
                dropped: Command::Center,
            }]
        );
        assert_eq!(
            accelerator_for(&config, Command::Maximize),
            Some(center_accelerator.as_str())
        );
        assert_eq!(accelerator_for(&config, Command::Center), None);
    }

    #[test]
    fn canonical_duplicate_accelerators_keep_the_first_command() {
        let (override_accelerator, canonical_accelerator) = if cfg!(target_os = "windows") {
            ("shift+alt+control+f2", "Control+Alt+Shift+F2")
        } else {
            ("alt+control+c", "Control+Alt+C")
        };
        let (config, issues) = parsed(&format!(
            "[hotkeys]\nmaximize = \"{override_accelerator}\"\n"
        ));

        assert_eq!(
            issues,
            [ConfigIssue::DuplicateAccelerator {
                accelerator: canonical_accelerator.to_owned(),
                kept: Command::Maximize,
                dropped: Command::Center,
            }]
        );
        assert_eq!(
            accelerator_for(&config, Command::Maximize),
            Some(override_accelerator)
        );
        assert_eq!(accelerator_for(&config, Command::Center), None);
    }

    #[test]
    fn malformed_toml_is_a_hard_error() {
        assert!(parse("[layout\ngap = 1").is_err());
    }

    #[test]
    fn unknown_keys_are_a_hard_error() {
        let error = parse("[layout]\ngapp = 1.0\n").unwrap_err();

        assert!(error.contains("gapp"), "error should name the key: {error}");
    }

    #[test]
    fn missing_file_loads_defaults() {
        let path = std::env::temp_dir().join("panes-config-test-missing/config.toml");

        let (config, issues) = load_from_path(&path).expect("missing file is not an error");

        assert_eq!(config, AppConfig::default());
        assert_eq!(issues, Vec::new());
    }

    #[test]
    fn config_file_is_loaded_from_disk() {
        let directory = std::env::temp_dir().join(format!(
            "panes-config-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).expect("create temp dir");
        let path = directory.join("config.toml");
        std::fs::write(&path, "[layout]\ngap = 12.0\n").expect("write config");

        let (config, issues) = load_from_path(&path).expect("config should load");

        assert_eq!(config.layout.gap, 12.0);
        assert_eq!(issues, Vec::new());

        std::fs::remove_dir_all(&directory).expect("clean up temp dir");
    }

    #[test]
    #[cfg(unix)]
    fn saving_linked_config_preserves_link_and_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("settings");
        let link = dir.path().join("config.toml");
        std::fs::write(&target, "# keep me").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&target, &link).unwrap();
        save_launch_at_login(&link, true).unwrap();
        assert!(link.is_symlink());
        assert!(load_from_path(&target).unwrap().0.launch_at_login);
        assert_eq!(
            target.metadata().unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[test]
    fn launch_at_login_persistence_preserves_existing_config() {
        let directory = std::env::temp_dir().join(format!(
            "panes-config-test-save-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).expect("create temp dir");
        let path = directory.join("config.toml");
        std::fs::write(
            &path,
            "# keep this comment\n[layout]\ngap = 12.0\n\n[general]\nlaunch-at-login = false\n",
        )
        .expect("write config");

        save_launch_at_login(&path, true).expect("preference should save");
        let saved = std::fs::read_to_string(&path).expect("read saved config");
        let (config, issues) = load_from_path(&path).expect("saved config should load");

        assert!(saved.contains("# keep this comment"));
        assert!(saved.contains("gap = 12.0"));
        assert!(config.launch_at_login);
        assert_eq!(config.layout.gap, 12.0);
        assert_eq!(issues, Vec::new());

        std::fs::remove_dir_all(&directory).expect("clean up temp dir");
    }

    #[test]
    fn launch_at_login_persistence_creates_a_missing_config() {
        let directory = std::env::temp_dir().join(format!(
            "panes-config-test-create-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let path = directory.join("nested").join("config.toml");

        save_launch_at_login(&path, true).expect("preference should save");
        let (config, issues) = load_from_path(&path).expect("saved config should load");

        assert!(config.launch_at_login);
        assert_eq!(issues, Vec::new());

        std::fs::remove_dir_all(&directory).expect("clean up temp dir");
    }

    #[test]
    fn launch_at_login_persistence_supports_an_inline_general_table() {
        let directory = std::env::temp_dir().join(format!(
            "panes-config-test-inline-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).expect("create temp dir");
        let path = directory.join("config.toml");
        std::fs::write(&path, "general = { launch-at-login = false }\n").expect("write config");

        save_launch_at_login(&path, true).expect("preference should save");
        let (config, issues) = load_from_path(&path).expect("saved config should load");

        assert!(config.launch_at_login);
        assert_eq!(issues, Vec::new());

        std::fs::remove_dir_all(&directory).expect("clean up temp dir");
    }

    #[test]
    fn failed_config_load_never_becomes_a_login_preference() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for text in ["[", "[layout]\nunknown = 1"] {
            std::fs::write(&path, text).unwrap();
            let loaded = load_at(path.clone());
            assert!(loaded.error.is_some());
            assert_eq!(loaded.login_preference(), None);
            assert!(save_launch_at_login(&path, true).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        std::fs::write(&path, "[general]\nlaunch-at-login = false").unwrap();
        assert_eq!(load_at(path).login_preference(), Some(false));
    }

    #[test]
    fn parse_errors_carry_the_file_path() {
        let directory = std::env::temp_dir().join(format!(
            "panes-config-test-parse-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).expect("create temp dir");
        let path = directory.join("config.toml");
        std::fs::write(&path, "not valid toml [").expect("write config");

        let error = load_from_path(&path).expect_err("parse should fail");

        match &error {
            ConfigError::Parse {
                path: error_path, ..
            } => assert_eq!(error_path, &path),
            other => panic!("unexpected error {other:?}"),
        }

        std::fs::remove_dir_all(&directory).expect("clean up temp dir");
    }

    #[test]
    fn default_config_path_ends_with_panes_config_toml() {
        if let Some(path) = default_config_path() {
            assert!(path.ends_with("panes/config.toml"));
        }
    }
}
