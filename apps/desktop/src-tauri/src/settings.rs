//! Serde-backed desktop settings and their Tauri persistence commands.
//!
//! Settings are stored as pretty-printed JSON in the settings file of the Lys
//! home that the host resolved at startup (`LysHome::settings_path`). Loading
//! a missing file creates the Lys home directory when needed and writes the
//! defaults; saving never creates it.

pub mod commands;
pub mod email;
pub mod generation;
pub mod host_name;
mod json;
pub mod load_configuration;
pub mod location;
pub mod mcp;
pub mod providers;
pub mod runtime;
pub mod secrets;
pub mod tools;

use email::EmailSettings;
use generation::GenerationSettings;
use json::parse_json_object;
use load_configuration::LoadConfigurationSettings;
use location::LocationSettings;
use mcp::McpSettings;
use providers::ProvidersSettings;
use runtime::RunTimeSettings;
use secrets::SecretsSettings;
use tools::ToolSettings;

use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Deserializer, Serialize};

use crate::utils::lys_home::LysHome;

/// Number of temporary files this process has named, so that two saves
/// running at once in one process never share a temporary file.
static TEMPORARY_FILE_COUNT: AtomicU64 = AtomicU64::new(0);

/// Last part of a temporary file's name, after the saved file's name, the
/// process id, and the number.
const TEMPORARY_FILE_NAME_ENDING: &str = ".tmp";

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
/// Complete persisted Lys settings value.
///
/// The private fields group runtime, generation, load configuration, secrets,
/// tools, location, MCP server, provider, and email settings in the
/// serialized JSON representation while keeping those groups behind the
/// settings module's API boundary. The value, each group, and each object
/// inside a group are read from a JSON object only, as the `@lys/share`
/// schemas read them: an array in their place is refused. A missing group
/// takes that group's defaults; the load configuration group's default is
/// empty, the secrets group's default holds no key and no password, the
/// tools group's default puts no tool on Just run and saves no tool switch,
/// the location group's default saves no location, the MCP group's default
/// lists no server and switches every server Lys ships off, the providers
/// group's default turns LM Studio on at its default address, and the email
/// group's default saves no account. A group the value does not hold, such
/// as the `model` group of files written before the local context estimate
/// was removed, is ignored when loading and left out of the next save.
pub struct LysSettings {
    /// Process settings and default-model selection in the `runtime` object.
    runtime: RunTimeSettings,
    /// Generation parameters in the serialized `generation` object.
    generation: GenerationSettings,
    /// Default and per-model load settings in the `loadConfiguration` object.
    load_configuration: LoadConfigurationSettings,
    /// Secrets, such as the Tavily API key, in the `secrets` object.
    secrets: SecretsSettings,
    /// Tools set to Just run and saved tool switches, in the `tools` object.
    tools: ToolSettings,
    /// Location the person saved, in the `location` object.
    location: LocationSettings,
    /// MCP servers Lys connects to, in the `mcp` object.
    mcp: McpSettings,
    /// Providers that are on and the servers' addresses, in the `providers`
    /// object.
    providers: ProvidersSettings,
    /// Email account the person saved, in the `email` object.
    email: EmailSettings,
}

/// Deserializes the settings from a JSON object only.
impl<'de> Deserialize<'de> for LysSettings {
    /// Reads the settings object, each group from a JSON object only.
    ///
    /// # Errors
    ///
    /// Returns the deserializer's error when the input or a group is not a
    /// JSON object, or a group breaks its own rules.
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let stored: StoredLysSettings = parse_json_object(deserializer)?;

        Ok(Self::from(stored))
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
/// The settings JSON object with each group read from a JSON object only.
///
/// Serde's derived groups would also read a JSON array as their fields in
/// order; the `@lys/share` schemas refuse that form, so each group is read
/// from an object first, as the `mcp` group's own reader does. A missing
/// group takes its default, and an unknown group is ignored.
struct StoredLysSettings {
    /// The `runtime` object.
    #[serde(deserialize_with = "parse_json_object")]
    runtime: RunTimeSettings,
    /// The `generation` object.
    #[serde(deserialize_with = "parse_json_object")]
    generation: GenerationSettings,
    /// The `loadConfiguration` object.
    #[serde(deserialize_with = "parse_json_object")]
    load_configuration: LoadConfigurationSettings,
    /// The `secrets` object.
    #[serde(deserialize_with = "parse_json_object")]
    secrets: SecretsSettings,
    /// The `tools` object.
    #[serde(deserialize_with = "parse_json_object")]
    tools: ToolSettings,
    /// The `location` object.
    #[serde(deserialize_with = "parse_json_object")]
    location: LocationSettings,
    /// The `mcp` object.
    #[serde(deserialize_with = "parse_json_object")]
    mcp: McpSettings,
    /// The `providers` object.
    #[serde(deserialize_with = "parse_json_object")]
    providers: ProvidersSettings,
    /// The `email` object.
    #[serde(deserialize_with = "parse_json_object")]
    email: EmailSettings,
}

impl From<StoredLysSettings> for LysSettings {
    /// Takes every group as stored.
    fn from(stored: StoredLysSettings) -> Self {
        Self {
            runtime: stored.runtime,
            generation: stored.generation,
            load_configuration: stored.load_configuration,
            secrets: stored.secrets,
            tools: stored.tools,
            location: stored.location,
            mcp: stored.mcp,
            providers: stored.providers,
            email: stored.email,
        }
    }
}

impl LysSettings {
    /// Loads settings from the settings file under `lys_home`, creating and
    /// saving defaults when the file is absent.
    ///
    /// Existing files are read as UTF-8 JSON and deserialized with the serde
    /// defaults and validation described by the settings types; they are not
    /// rewritten, including when a group is missing. A missing file causes
    /// `create_parent_dir` to create the Lys home directory if needed, then
    /// writes a default settings document before returning those defaults.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be read, JSON cannot be parsed,
    /// the Lys home directory cannot be created, or default settings cannot be
    /// written. A file that cannot be read or parsed is left as it is.
    pub fn load_settings(lys_home: &LysHome) -> Result<Self, String> {
        load_settings_file(&lys_home.settings_path())
    }

    /// Returns the location the person saved, which may hold no part.
    pub fn location(&self) -> &LocationSettings {
        &self.location
    }

    /// Returns the tool choices the person saved.
    pub fn tools(&self) -> &ToolSettings {
        &self.tools
    }

    /// Serializes settings as pretty-printed JSON and replaces the settings file
    /// under `lys_home` atomically, readable only by its owner.
    ///
    /// A trailing newline is written. This method does not create a missing
    /// Lys home directory; callers that need that behavior must create it first
    /// or use the missing-file path through loading.
    ///
    /// # Errors
    ///
    /// Returns an error when serde serialization or filesystem writing fails.
    pub fn save_settings(&self, lys_home: &LysHome) -> Result<(), String> {
        save_settings_file(self, &lys_home.settings_path())
    }
}

/// Loads the settings stored at `path`, creating the file when it is absent.
///
/// # Errors
///
/// Returns an error when the file cannot be read or parsed, or when creating
/// it fails. Nothing is written when reading or parsing fails.
fn load_settings_file(path: &Path) -> Result<LysSettings, String> {
    match find_settings_file(path)? {
        Some(settings) => Ok(settings),
        None => create_settings_file(path),
    }
}

/// Reads the settings stored at `path`, such as the settings file of the Lys
/// home, without creating it, or `None` when there is no file. An existing
/// file is read as [`LysSettings::load_settings`] reads it.
///
/// # Errors
///
/// Returns an error naming `path` when the file cannot be read or JSON cannot
/// be parsed. Nothing is written.
pub fn find_settings_file(path: &Path) -> Result<Option<LysSettings>, String> {
    match fs::read_to_string(path) {
        Ok(contents) => serde_json::from_str(&contents)
            .map(Some)
            .map_err(|err| format!("Failed to parse {}: {err}", path.display())),

        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),

        Err(err) => Err(format!("Failed to read {}: {err}", path.display())),
    }
}

/// Creates the settings file at `path` with every default, and returns those
/// settings.
///
/// The parent directory is created first, because the Lys home directory
/// might not exist yet.
///
/// # Errors
///
/// Returns an error when the parent directory cannot be created or the file
/// cannot be written.
fn create_settings_file(path: &Path) -> Result<LysSettings, String> {
    create_parent_dir(path)?;

    let settings = LysSettings::default();
    save_settings_file(&settings, path)?;

    Ok(settings)
}

/// Writes `settings` to `path` as pretty-printed JSON with a trailing newline,
/// replacing any file there atomically and readable only by its owner.
///
/// The parent directory is not created. See
/// [`save_owner_only_file_atomically`] for the replacement guarantee.
///
/// # Errors
///
/// Returns an error when serde serialization or filesystem writing fails; the
/// file at `path` is then left as it was.
fn save_settings_file(settings: &LysSettings, path: &Path) -> Result<(), String> {
    let settings_json = serde_json::to_string_pretty(settings)
        .map_err(|err| format!("Failed to serialize settings: {err}"))?;

    save_owner_only_file_atomically(path, format!("{settings_json}\n").as_bytes())
        .map_err(|err| format!("Failed to write {}: {err}", path.display()))
}

/// Replaces the file at `path` with `contents`, readable and writable only by
/// its owner on Unix.
///
/// The contents are written to a new temporary file beside `path` whose name
/// no other save shares, flushed to disk, and renamed over `path`. Another
/// process reading `path` therefore sees either the previous file or a
/// complete new one, never a partial write, also while another host saves the
/// same file. When two saves overlap, the one renamed last is kept whole. The
/// directory entry is not synced, so the rename itself is not promised to
/// survive a power loss. On failure the temporary file this call created is
/// removed and `path` is unchanged; a process that stops mid-save leaves its
/// temporary file, owner-only like `path`.
///
/// # Errors
///
/// Returns the first I/O error of creating, writing, syncing, or renaming,
/// including when the temporary file's name is already taken.
fn save_owner_only_file_atomically(path: &Path, contents: &[u8]) -> io::Result<()> {
    let temporary_path = build_temporary_path(path);
    let temporary_file = create_owner_only_file(&temporary_path)?;
    let written = save_temporary_file_and_rename(temporary_file, &temporary_path, path, contents);
    if written.is_err() {
        // The write already failed; a failed removal of the temporary file
        // this call created must not replace that error.
        let _ = fs::remove_file(&temporary_path);
    }

    written
}

/// Builds a temporary path beside `path` that no other save shares: its file
/// name followed by `.`, this process's id, `.`, the number of temporary files
/// this process named before, and `.tmp`.
///
/// Another host saving the same file runs in another process, so its names
/// differ. Only a later process with a reused id can meet a name that a
/// stopped process left behind; creating the file then fails instead of
/// writing into it.
fn build_temporary_path(path: &Path) -> PathBuf {
    let temporary_file_number = TEMPORARY_FILE_COUNT.fetch_add(1, Ordering::Relaxed);
    let mut file_name = path.file_name().map(OsString::from).unwrap_or_default();
    file_name.push(format!(
        ".{}.{temporary_file_number}{TEMPORARY_FILE_NAME_ENDING}",
        process::id()
    ));

    path.with_file_name(file_name)
}

/// Answers whether `name` has the form [`build_temporary_path`] gives the
/// temporary file of a save of the file named `saved_file_name`: that name,
/// `.`, one or more ASCII digits, `.`, one or more ASCII digits, and `.tmp`.
///
/// Both names are compared in lowercase, as the backend's tool call policy
/// compares path parts, so a name in other letter case matches too. A name
/// that is not UTF-8 is compared with its invalid bytes replaced, which no
/// digit matches. The shared cases in
/// `packages/share/test/fixtures/settings-file-copy-names.json` keep this
/// and the policy's `SETTINGS_FILE_COPY_ENDING_PATTERN` alike.
pub fn is_temporary_file_name(name: &OsStr, saved_file_name: &OsStr) -> bool {
    let name = name.to_string_lossy().to_lowercase();
    let saved_file_name = saved_file_name.to_string_lossy().to_lowercase();
    let Some(numbers) = name
        .strip_prefix(saved_file_name.as_str())
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(|rest| rest.strip_suffix(TEMPORARY_FILE_NAME_ENDING))
    else {
        return false;
    };

    numbers
        .split_once('.')
        .is_some_and(|(process_id, number)| is_digit_run(process_id) && is_digit_run(number))
}

/// Answers whether `text` is one or more ASCII digits.
fn is_digit_run(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// Writes `contents` to the new temporary file at `temporary_path`, syncs it,
/// closes it, and renames it over `path`.
///
/// # Errors
///
/// Returns the first I/O error.
fn save_temporary_file_and_rename(
    mut temporary_file: fs::File,
    temporary_path: &Path,
    path: &Path,
    contents: &[u8],
) -> io::Result<()> {
    temporary_file.write_all(contents)?;
    temporary_file.sync_all()?;
    drop(temporary_file);

    fs::rename(temporary_path, path)
}

#[cfg(unix)]
/// Creates a new file at `path` for writing with mode `0600`, which the
/// process umask can only narrow.
///
/// Nothing that already exists at `path` is opened, truncated, or followed,
/// including a symbolic link.
///
/// # Errors
///
/// Returns the I/O error of creating the file, such as `AlreadyExists` when
/// `path` names an existing entry.
fn create_owner_only_file(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
/// Creates a new file at `path` for writing; permissions are left to the
/// platform.
///
/// Nothing that already exists at `path` is opened or truncated.
///
/// # Errors
///
/// Returns the I/O error of creating the file, such as `AlreadyExists` when
/// `path` names an existing entry.
fn create_owner_only_file(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

/// Attempts to create the parent directory returned for a settings path.
///
/// This calls `create_dir_all` for the `Path::parent` result, including an
/// empty parent produced by some bare relative paths; callers therefore need a
/// path whose parent is accepted by the filesystem.
///
/// # Errors
///
/// Returns an error when directory creation fails.
fn create_parent_dir(path: &Path) -> Result<(), String> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)
            .map_err(|err| format!("Failed to create {}: {err}", directory.display()))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsStr,
        fs,
        path::{Path, PathBuf},
    };

    use serde_json::{json, Value};

    use super::{
        build_temporary_path, create_owner_only_file, find_settings_file, is_temporary_file_name,
        load_settings_file, save_settings_file, LysSettings,
    };
    use crate::tools::test_directory::TestDirectory;

    /// Stored settings that differ from every default and have no load
    /// configuration group.
    fn get_settings_without_load_configuration() -> Value {
        json!({
            "runtime": {
                "autoStartBackend": false,
                "autoStartVmo": false,
                "autoStartVoice": true,
                "defaultModel": "qwen/qwen3-8b",
                "backendAddress": "http://127.0.0.1:23456"
            },
            "generation": { "temperature": 0.2, "replyCeiling": 512 }
        })
    }

    /// Load configuration group of a settings file that sets no load setting.
    fn get_empty_load_configuration() -> Value {
        json!({ "default": {}, "models": {} })
    }

    /// Stored settings whose load configuration has a hand-written default
    /// and one model's settings, with saved Tavily, Ollama, and Groq API keys,
    /// a location, two MCP servers of which one is switched off, the built-in
    /// email server switched on, LM Studio and Groq on, and an email account
    /// with its password.
    fn get_complete_settings() -> Value {
        let mut settings = get_settings_without_load_configuration();
        settings["loadConfiguration"] = json!({
            "default": { "contextLength": 4096, "numExperts": 2 },
            "models": { "qwen/qwen3-8b": { "contextLength": 16384 } }
        });
        settings["secrets"] = json!({ "tavilyApiKey": "tvly-synthetic-0123456789" });
        settings["tools"] = json!({
            "justRun": ["read_page", "read_text_file"],
            "switches": { "read_page": true, "search_files": false }
        });
        settings["location"] = json!({ "city": "Lyon", "region": null, "country": "France" });
        settings["mcp"] = json!({
            "servers": [
                {
                    "name": "files",
                    "transport": "stdio",
                    "command": "/opt/homebrew/bin/npx",
                    "arguments": ["-y", "@modelcontextprotocol/server-filesystem"],
                    "environment": [{ "name": "LOG_LEVEL", "value": "env-synthetic-value" }],
                    "enabled": true
                },
                {
                    "name": "docs",
                    "transport": "http",
                    "url": "https://mcp.example.com/mcp",
                    "headers": [{ "name": "Authorization", "value": "Bearer header-synthetic-value" }],
                    "enabled": false
                }
            ],
            "builtIn": { "email": { "enabled": true, "lysEnabled": true } }
        });
        settings["secrets"]["ollamaApiKey"] = json!("ollama-synthetic-0123456789");
        settings["secrets"]["groqApiKey"] = json!("gsk_synthetic_0123456789");
        settings["secrets"]["emailPassword"] = json!("email-synthetic-password");
        settings["secrets"]["lysEmailPassword"] = json!("lys-email-synthetic-password");
        settings["providers"] = json!({
            "enabled": ["lmStudio", "groq"],
            "lmStudio": { "address": "studio-box.local:1234" },
            "ollama": { "address": null }
        });
        settings["email"] = json!({
            "account": {
                "address": "person@example.com",
                "displayName": "A Person",
                "userName": "person@example.com",
                "signature": "",
                "imap": { "host": "imap.example.com", "port": 993, "security": "tls" },
                "smtp": { "host": "smtp.example.com", "port": 587, "security": "starttls" },
                "serverKeepsSentCopy": true
            },
            "lysAccount": {
                "address": "lys@example.net",
                "displayName": "Lys",
                "userName": "lys@example.net",
                "signature": "",
                "imap": { "host": "imap.example.net", "port": 993, "security": "tls" },
                "smtp": { "host": "smtp.example.net", "port": 465, "security": "tls" },
                "serverKeepsSentCopy": false
            }
        });

        settings
    }

    /// Secrets group of a settings file without a saved key or password.
    fn get_empty_secrets() -> Value {
        json!({
            "tavilyApiKey": null,
            "ollamaApiKey": null,
            "groqApiKey": null,
            "emailPassword": null,
            "lysEmailPassword": null
        })
    }

    /// Providers group of a settings file without one: LM Studio on at its
    /// default address.
    fn get_default_providers() -> Value {
        json!({
            "enabled": ["lmStudio"],
            "lmStudio": { "address": null },
            "ollama": { "address": null }
        })
    }

    /// Tools group of a settings file in which every tool asks first and no
    /// tool has a saved switch.
    fn get_empty_tools() -> Value {
        json!({ "justRun": [], "switches": {} })
    }

    /// Location group of a settings file without a saved location.
    fn get_empty_location() -> Value {
        json!({ "city": null, "region": null, "country": null })
    }

    /// MCP group of a settings file that lists no server and switches every
    /// server Lys ships off.
    fn get_empty_mcp() -> Value {
        json!({
            "servers": [],
            "builtIn": { "email": { "enabled": false, "lysEnabled": false } }
        })
    }

    /// Email group of a settings file without a saved account.
    fn get_empty_email() -> Value {
        json!({ "account": null, "lysAccount": null })
    }

    /// Email account of the complete settings as an array of its six fields
    /// in the order the account declares them, which serde's derived reader
    /// alone would read as the account.
    fn get_email_account_as_array() -> Value {
        let account = &get_complete_settings()["email"]["account"];

        json!([
            account["address"],
            account["displayName"],
            account["userName"],
            account["signature"],
            account["imap"],
            account["smtp"],
            account["serverKeepsSentCopy"]
        ])
    }

    /// Reads the settings file at `path` as JSON.
    fn read_settings_json(path: &PathBuf) -> Value {
        let contents = fs::read_to_string(path).expect("read the settings file");

        serde_json::from_str(&contents).expect("a settings file holding JSON")
    }

    /// Returns the JSON form the settings commands exchange with the renderer.
    fn get_settings_json(settings: &LysSettings) -> Value {
        serde_json::to_value(settings).expect("settings that serialize")
    }

    /// Loads `stored_text` from a settings file of its own, and checks that
    /// loading fails and leaves the file as it was.
    ///
    /// Returns the load failure's message.
    fn assert_loading_fails_without_rewriting(stored_text: &str) -> String {
        let directory = TestDirectory::create("settings-unusable");
        let path = directory.create_file("settings.json", stored_text);

        let failure = load_settings_file(&path).expect_err("an unusable settings file");

        assert_eq!(
            fs::read_to_string(&path).expect("read the settings file"),
            stored_text
        );
        failure
    }

    /// Lists the names of the temporary files in `directory`.
    fn list_temporary_file_names(directory: &Path) -> Vec<String> {
        fs::read_dir(directory)
            .expect("list the directory")
            .map(|entry| entry.expect("read a directory entry").file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect()
    }

    /// Checks that loading a missing settings file writes the loaded settings
    /// to it: the load configuration, secrets, tools, location, MCP, and email
    /// groups empty, and the providers at their defaults.
    #[test]
    fn creates_a_missing_file_with_an_empty_load_configuration() {
        let directory = TestDirectory::create("settings-create");
        let path = directory.path().join("settings.json");

        let settings = load_settings_file(&path).expect("settings for a missing file");

        let stored = read_settings_json(&path);
        assert_eq!(stored, get_settings_json(&settings));
        assert_eq!(stored["loadConfiguration"], get_empty_load_configuration());
        assert_eq!(stored["secrets"], get_empty_secrets());
        assert_eq!(stored["tools"], get_empty_tools());
        assert_eq!(stored["location"], get_empty_location());
        assert_eq!(stored["mcp"], get_empty_mcp());
        assert_eq!(stored["providers"], get_default_providers());
        assert_eq!(stored["email"], get_empty_email());
    }

    #[test]
    fn creates_the_missing_parent_directory_of_a_missing_file() {
        let directory = TestDirectory::create("settings-create-home");
        let path = directory.path().join("lys-home").join("settings.json");

        let settings = load_settings_file(&path).expect("settings for a missing Lys home");

        assert_eq!(read_settings_json(&path), get_settings_json(&settings));
    }

    /// Checks that loading a settings file without the load configuration or
    /// the later groups, email among them, reads them as empty, the providers
    /// as their defaults, and leaves the file's text as it was.
    #[test]
    fn reads_a_file_without_a_load_configuration_without_rewriting_it() {
        let directory = TestDirectory::create("settings-without-group");
        let stored_text = get_settings_without_load_configuration().to_string();
        let path = directory.create_file("settings.json", &stored_text);

        let settings = load_settings_file(&path).expect("settings for a file without the group");

        let mut expected = get_settings_without_load_configuration();
        expected["loadConfiguration"] = get_empty_load_configuration();
        expected["secrets"] = get_empty_secrets();
        expected["tools"] = get_empty_tools();
        expected["location"] = get_empty_location();
        expected["mcp"] = get_empty_mcp();
        expected["providers"] = get_default_providers();
        expected["email"] = get_empty_email();
        assert_eq!(get_settings_json(&settings), expected);
        assert_eq!(
            fs::read_to_string(&path).expect("read the settings file"),
            stored_text
        );
    }

    #[test]
    fn keeps_voice_off_at_launch_for_a_file_saved_before_the_voice_switch() {
        let directory = TestDirectory::create("settings-without-voice-switch");
        let mut stored = get_complete_settings();
        stored["runtime"]
            .as_object_mut()
            .expect("a runtime group")
            .remove("autoStartVoice");
        let path = directory.create_file("settings.json", stored.to_string());

        let settings = load_settings_file(&path).expect("settings for an older file");

        let runtime = &get_settings_json(&settings)["runtime"];
        assert_eq!(runtime["autoStartVoice"], json!(false));
        assert_eq!(runtime["autoStartBackend"], json!(false));
    }

    #[test]
    fn starts_vmo_at_launch_for_a_file_saved_before_the_vmo_switch() {
        let directory = TestDirectory::create("settings-without-vmo-switch");
        let mut stored = get_complete_settings();
        stored["runtime"]
            .as_object_mut()
            .expect("a runtime group")
            .remove("autoStartVmo");
        let path = directory.create_file("settings.json", stored.to_string());

        let settings = load_settings_file(&path).expect("settings for an older file");

        let runtime = &get_settings_json(&settings)["runtime"];
        assert_eq!(runtime["autoStartVmo"], json!(true));
        assert_eq!(runtime["autoStartBackend"], json!(false));
    }

    #[test]
    fn ignores_the_retired_model_group_and_saves_without_it() {
        let directory = TestDirectory::create("settings-retired-model-group");
        let mut stored = get_complete_settings();
        stored["model"] = json!({ "contextSize": 4096 });
        let path = directory.create_file("settings.json", stored.to_string());
        let saved_path = directory.path().join("saved.json");

        let settings = load_settings_file(&path).expect("settings for an older file");
        save_settings_file(&settings, &saved_path).expect("save the settings");

        assert_eq!(get_settings_json(&settings), get_complete_settings());
        assert_eq!(read_settings_json(&saved_path), get_complete_settings());
    }

    #[test]
    fn ignores_a_newer_group_and_newer_runtime_generation_and_secrets_fields_and_saves_without_them(
    ) {
        let directory = TestDirectory::create("settings-newer-fields");
        let mut stored = get_complete_settings();
        stored["futureGroup"] = json!({ "enabled": true });
        stored["runtime"]["futureField"] = json!(1);
        stored["generation"]["topK"] = json!(40);
        stored["secrets"]["futureApiKey"] = json!("future-synthetic-value");
        let path = directory.create_file("settings.json", stored.to_string());
        let saved_path = directory.path().join("saved.json");

        let settings = load_settings_file(&path).expect("settings for a newer file");
        save_settings_file(&settings, &saved_path).expect("save the settings");

        assert_eq!(get_settings_json(&settings), get_complete_settings());
        assert_eq!(read_settings_json(&saved_path), get_complete_settings());
    }

    #[test]
    fn returns_a_complete_file_without_rewriting_it() {
        let directory = TestDirectory::create("settings-complete");
        let stored_text = get_complete_settings().to_string();
        let path = directory.create_file("settings.json", &stored_text);

        let settings = load_settings_file(&path).expect("settings for a complete file");

        assert_eq!(get_settings_json(&settings), get_complete_settings());
        assert_eq!(
            fs::read_to_string(&path).expect("read the settings file"),
            stored_text
        );
    }

    /// Checks that a providers group saved before several providers could be
    /// on loads with its `active` provider on, or LM Studio when it names
    /// none, leaves the file's text as it was, and is saved as an `enabled`
    /// list without `active`.
    #[test]
    fn turns_on_the_active_provider_of_a_file_saved_before_several_could_be_on() {
        let cases = [
            (json!({ "active": "groq" }), json!(["groq"])),
            (json!({}), json!(["lmStudio"])),
        ];

        for (stored_choice, enabled) in cases {
            let directory = TestDirectory::create("settings-active-provider");
            let mut stored = get_complete_settings();
            stored["providers"] = stored_choice;
            stored["providers"]["lmStudio"] = json!({ "address": "studio-box.local:1234" });
            let stored_text = stored.to_string();
            let path = directory.create_file("settings.json", &stored_text);
            let saved_path = directory.path().join("saved.json");

            let settings = load_settings_file(&path).expect("settings for an older file");
            save_settings_file(&settings, &saved_path).expect("save the settings");

            let mut expected = get_complete_settings();
            expected["providers"]["enabled"] = enabled;
            assert_eq!(get_settings_json(&settings), expected);
            assert_eq!(read_settings_json(&saved_path), expected);
            assert_eq!(
                fs::read_to_string(&path).expect("read the settings file"),
                stored_text
            );
        }
    }

    /// Checks that the `enabled` list of a file wins over its `active`
    /// provider, an empty list included, and that a save writes the list in
    /// provider order without `active`.
    #[test]
    fn saves_the_enabled_providers_in_provider_order_without_the_active_provider() {
        let cases = [
            (json!(["groq", "lmStudio"]), json!(["lmStudio", "groq"])),
            (json!([]), json!([])),
        ];

        for (stored_enabled, enabled) in cases {
            let directory = TestDirectory::create("settings-enabled-providers");
            let mut stored = get_complete_settings();
            stored["providers"]["enabled"] = stored_enabled;
            stored["providers"]["active"] = json!("ollama");
            let path = directory.create_file("settings.json", stored.to_string());
            let saved_path = directory.path().join("saved.json");

            let settings = load_settings_file(&path).expect("settings with enabled providers");
            save_settings_file(&settings, &saved_path).expect("save the settings");

            let mut expected = get_complete_settings();
            expected["providers"]["enabled"] = enabled;
            assert_eq!(get_settings_json(&settings), expected);
            assert_eq!(read_settings_json(&saved_path), expected);
        }
    }

    #[test]
    fn fails_on_an_unusable_file_without_rewriting_it() {
        let mut invalid_group = get_complete_settings();
        invalid_group["loadConfiguration"]["default"]["contextLength"] = json!(0);
        let mut null_group = get_settings_without_load_configuration();
        null_group["loadConfiguration"] = Value::Null;
        let mut null_default = get_settings_without_load_configuration();
        null_default["loadConfiguration"] = json!({ "default": null });
        let mut spaced_key = get_complete_settings();
        spaced_key["secrets"]["tavilyApiKey"] = json!("tvly-key with space");
        let mut null_secrets = get_settings_without_load_configuration();
        null_secrets["secrets"] = Value::Null;
        let mut null_tools = get_settings_without_load_configuration();
        null_tools["tools"] = Value::Null;
        let mut invalid_tool_name = get_complete_settings();
        invalid_tool_name["tools"]["justRun"] = json!(["read page"]);
        let mut invalid_switch = get_complete_settings();
        invalid_switch["tools"]["switches"] = json!({ "read_page": "on" });
        let mut null_location = get_settings_without_load_configuration();
        null_location["location"] = Value::Null;
        let mut padded_place_name = get_complete_settings();
        padded_place_name["location"]["city"] = json!("Lyon ");
        let mut null_mcp = get_settings_without_load_configuration();
        null_mcp["mcp"] = Value::Null;
        let mut invalid_server_name = get_complete_settings();
        invalid_server_name["mcp"]["servers"][0]["name"] = json!("My Files");
        let mut plain_http_url = get_complete_settings();
        plain_http_url["mcp"]["servers"][1]["url"] = json!("http://mcp.example.com/mcp");
        let mut newer_load_field = get_complete_settings();
        newer_load_field["loadConfiguration"]["default"]["ropeScaling"] = json!(2);
        let mut newer_tools_field = get_complete_settings();
        newer_tools_field["tools"]["order"] = json!(["read_page"]);
        let mut newer_location_field = get_complete_settings();
        newer_location_field["location"]["latitude"] = json!(45.76);
        let mut newer_mcp_field = get_complete_settings();
        newer_mcp_field["mcp"]["enabled"] = json!(true);
        let mut newer_server_field = get_complete_settings();
        newer_server_field["mcp"]["servers"][1]["timeoutSeconds"] = json!(30);
        let lone_surrogate = get_complete_settings()
            .to_string()
            .replace("env-synthetic-value", "env-synthetic-value\\ud800");
        let unusable_files = [
            invalid_group.to_string(),
            null_group.to_string(),
            null_default.to_string(),
            spaced_key.to_string(),
            null_secrets.to_string(),
            null_tools.to_string(),
            invalid_tool_name.to_string(),
            invalid_switch.to_string(),
            null_location.to_string(),
            padded_place_name.to_string(),
            null_mcp.to_string(),
            invalid_server_name.to_string(),
            plain_http_url.to_string(),
            newer_load_field.to_string(),
            newer_tools_field.to_string(),
            newer_location_field.to_string(),
            newer_mcp_field.to_string(),
            newer_server_field.to_string(),
            lone_surrogate,
            String::from("{ not json"),
        ];

        for stored_text in unusable_files {
            let directory = TestDirectory::create("settings-unusable");
            let path = directory.create_file("settings.json", &stored_text);

            let failure = load_settings_file(&path).expect_err("an unusable settings file");

            assert!(failure.starts_with("Failed to parse "), "{failure}");
            assert_eq!(
                fs::read_to_string(&path).expect("read the settings file"),
                stored_text
            );
        }
    }

    /// Checks that loading fails with a parse failure, leaving the file's
    /// text as it was, for an unusable MCP switch, Lys's mailbox switch
    /// included, an unusable email group or account, an unknown field in
    /// either, Lys's account naming the person's mailbox, or an email
    /// password, Lys's included, with a control character.
    #[test]
    fn fails_on_unusable_switches_or_email_settings_without_rewriting_the_file() {
        let mut null_built_in = get_complete_settings();
        null_built_in["mcp"]["builtIn"] = Value::Null;
        let mut unknown_built_in_server = get_complete_settings();
        unknown_built_in_server["mcp"]["builtIn"]["github"] = json!({ "enabled": true });
        let mut text_server_switch = get_complete_settings();
        text_server_switch["mcp"]["servers"][0]["enabled"] = json!("on");
        let mut null_email = get_settings_without_load_configuration();
        null_email["email"] = Value::Null;
        let mut padded_display_name = get_complete_settings();
        padded_display_name["email"]["account"]["displayName"] = json!("A Person ");
        let mut plain_remote_imap = get_complete_settings();
        plain_remote_imap["email"]["account"]["imap"]["security"] = json!("plain");
        let mut newer_email_field = get_complete_settings();
        newer_email_field["email"]["signature"] = json!("Regards");
        let mut newer_account_field = get_complete_settings();
        newer_account_field["email"]["account"]["unknown"] = json!("value");
        let mut control_character_password = get_complete_settings();
        control_character_password["secrets"]["emailPassword"] = json!("email-synthetic\n");
        let mut same_mailbox_twice = get_complete_settings();
        same_mailbox_twice["email"]["lysAccount"] =
            get_complete_settings()["email"]["account"].clone();
        let mut control_character_lys_password = get_complete_settings();
        control_character_lys_password["secrets"]["lysEmailPassword"] = json!("lys-synthetic\n");
        let mut text_lys_switch = get_complete_settings();
        text_lys_switch["mcp"]["builtIn"]["email"]["lysEnabled"] = json!("on");
        let unusable_files = [
            null_built_in.to_string(),
            unknown_built_in_server.to_string(),
            text_server_switch.to_string(),
            null_email.to_string(),
            padded_display_name.to_string(),
            plain_remote_imap.to_string(),
            newer_email_field.to_string(),
            newer_account_field.to_string(),
            control_character_password.to_string(),
            same_mailbox_twice.to_string(),
            control_character_lys_password.to_string(),
            text_lys_switch.to_string(),
        ];

        for stored_text in unusable_files {
            let directory = TestDirectory::create("settings-unusable");
            let path = directory.create_file("settings.json", &stored_text);

            let failure = load_settings_file(&path).expect_err("an unusable settings file");

            assert!(failure.starts_with("Failed to parse "), "{failure}");
            assert_eq!(
                fs::read_to_string(&path).expect("read the settings file"),
                stored_text
            );
        }
    }

    /// Checks that loading fails with a parse failure, leaving the file's
    /// text as it was, when the enabled providers name a provider twice or
    /// an unknown one, or are not a list, when the `active` provider is
    /// unknown, also beside an `enabled` list, or when the providers group
    /// has an unknown field.
    #[test]
    fn fails_on_unusable_providers_without_rewriting_the_file() {
        let unusable_groups = [
            json!({ "enabled": ["groq", "lmStudio", "groq"] }),
            json!({ "enabled": ["lmStudio", "openai"] }),
            json!({ "enabled": null }),
            json!({ "enabled": "groq" }),
            json!({ "enabled": ["groq"], "active": "openai" }),
            json!({ "active": "openai" }),
            json!({ "enabled": ["groq"], "default": "groq" }),
        ];

        for providers in unusable_groups {
            let mut settings = get_complete_settings();
            settings["providers"] = providers;

            let failure = assert_loading_fails_without_rewriting(&settings.to_string());

            assert!(failure.starts_with("Failed to parse "), "{failure}");
        }
    }

    /// Checks that loading fails with a parse failure, leaving the file's
    /// text as it was, when an array stands in place of a group or of an
    /// object inside one, the built-in MCP switches and the email objects
    /// among them, or when the whole document is an array or null.
    #[test]
    fn fails_when_the_document_or_an_object_in_it_is_not_a_json_object_without_rewriting_it() {
        // Each pointer names an object of the complete settings (`~1` escapes
        // the `/` of a model key); an array in its place is refused.
        let arrays_in_place_of_objects = [
            (
                "/runtime",
                json!([false, false, "qwen/qwen3-8b", "http://127.0.0.1:23456"]),
            ),
            ("/generation", json!([0.2, 512])),
            ("/loadConfiguration", json!([{}, {}])),
            ("/loadConfiguration/default", json!([4096])),
            ("/loadConfiguration/models/qwen~1qwen3-8b", json!([16384])),
            ("/secrets", json!(["tvly-synthetic-0123456789"])),
            ("/secrets", json!([])),
            ("/tools", json!([[], {}])),
            ("/location", json!(["Paris", null, null])),
            ("/location", json!([])),
            ("/mcp", json!([[]])),
            (
                "/providers",
                json!([["lmStudio", "groq"], "groq", { "address": null }, { "address": null }]),
            ),
            ("/providers/lmStudio", json!(["10.0.0.5:1234"])),
            ("/providers/ollama", json!([null])),
            ("/mcp/builtIn", json!([{ "enabled": true }])),
            ("/mcp/builtIn/email", json!([true])),
            ("/email", json!([null])),
            ("/email/account", get_email_account_as_array()),
            (
                "/email/account/imap",
                json!(["imap.example.com", 993, "tls"]),
            ),
            (
                "/email/account/smtp",
                json!(["smtp.example.com", 587, "starttls"]),
            ),
        ];
        let mut unusable_files: Vec<String> = arrays_in_place_of_objects
            .into_iter()
            .map(|(pointer, array)| {
                let mut settings = get_complete_settings();
                *settings
                    .pointer_mut(pointer)
                    .expect("an object of the settings") = array;
                settings.to_string()
            })
            .collect();
        unusable_files.extend([String::from("[]"), String::from("null")]);

        for stored_text in unusable_files {
            let failure = assert_loading_fails_without_rewriting(&stored_text);

            assert!(failure.starts_with("Failed to parse "), "{failure}");
        }
    }

    #[test]
    fn a_load_failure_names_the_line_where_reading_stopped() {
        // Pretty-printed, as saves write the file, so each value has a line
        // of its own. A value of the wrong type stops reading on its own
        // line. A rule a string breaks is found once the string is read, and
        // the JSON reader then names the end of the string's object; a list
        // that names a provider twice is found once the list is read, and the
        // reader names the end of the list's object.
        let unusable_values = [
            (json!({ "generation": { "temperature": "hot" } }), 3),
            (
                json!({ "providers": { "lmStudio": { "address": "http://127.0.0.1:1234" } } }),
                5,
            ),
            (json!({ "providers": { "enabled": ["groq", "groq"] } }), 7),
            (
                json!({ "loadConfiguration": { "models": { "qwen/qwen3-8b": { "contextLength": 0 } } } }),
                5,
            ),
        ];

        for (settings, line) in unusable_values {
            let stored_text =
                serde_json::to_string_pretty(&settings).expect("settings that serialize");

            let failure = assert_loading_fails_without_rewriting(&stored_text);

            assert!(
                failure.contains(&format!(" at line {line} column ")),
                "{failure}"
            );
        }
    }

    #[test]
    fn fails_when_the_settings_path_cannot_be_read() {
        let directory = TestDirectory::create("settings-unreadable");
        let path = directory.create_subdirectory("settings.json");

        let failure = load_settings_file(&path).expect_err("a directory at the settings path");

        assert!(failure.starts_with("Failed to read "), "{failure}");
    }

    #[test]
    fn finds_no_settings_for_a_missing_file_and_creates_nothing() {
        let directory = TestDirectory::create("settings-find-missing");
        let path = directory.path().join("lys-home").join("settings.json");

        let settings = find_settings_file(&path).expect("no failure for a missing file");

        assert!(settings.is_none());
        assert!(!directory.path().join("lys-home").exists());
    }

    #[test]
    fn finds_the_saved_location_of_an_existing_file_without_rewriting_it() {
        let directory = TestDirectory::create("settings-find-existing");
        let stored_text = get_complete_settings().to_string();
        let path = directory.create_file("settings.json", &stored_text);

        let settings = find_settings_file(&path)
            .expect("a readable file")
            .expect("settings for an existing file");

        assert!(settings.location().is_saved());
        assert_eq!(get_settings_json(&settings), get_complete_settings());
        assert_eq!(
            fs::read_to_string(&path).expect("read the settings file"),
            stored_text
        );
    }

    #[test]
    fn finding_fails_on_an_unreadable_or_unusable_file() {
        let directory = TestDirectory::create("settings-find-failure");
        let unreadable_path = directory.create_subdirectory("settings.json");
        let unusable_path = directory.create_file("unusable.json", "{ not json");

        let read_failure = find_settings_file(&unreadable_path).expect_err("a directory");
        let parse_failure = find_settings_file(&unusable_path).expect_err("invalid JSON");

        assert!(
            read_failure.starts_with("Failed to read "),
            "{read_failure}"
        );
        assert!(
            parse_failure.starts_with("Failed to parse "),
            "{parse_failure}"
        );
    }

    #[test]
    fn saved_settings_load_back_unchanged() {
        let directory = TestDirectory::create("settings-round-trip");
        let source_path = directory.create_file("source.json", get_complete_settings().to_string());
        let settings = load_settings_file(&source_path).expect("settings for a complete file");
        let saved_path = directory.path().join("saved.json");

        save_settings_file(&settings, &saved_path).expect("save the settings");

        let reloaded = load_settings_file(&saved_path).expect("settings that load back");
        assert_eq!(get_settings_json(&reloaded), get_complete_settings());
    }

    #[test]
    fn reads_saved_api_keys_and_hides_them_from_debug_output() {
        let directory = TestDirectory::create("settings-secret");
        let path = directory.create_file("settings.json", get_complete_settings().to_string());

        let settings = load_settings_file(&path).expect("settings with keys");

        let secrets = &get_settings_json(&settings)["secrets"];
        assert_eq!(secrets["tavilyApiKey"], json!("tvly-synthetic-0123456789"));
        assert_eq!(
            secrets["ollamaApiKey"],
            json!("ollama-synthetic-0123456789")
        );
        assert_eq!(secrets["groqApiKey"], json!("gsk_synthetic_0123456789"));
        let debug_output = format!("{settings:?}");
        for key_text in ["tvly-synthetic", "ollama-synthetic", "gsk_synthetic"] {
            assert!(!debug_output.contains(key_text), "{key_text}");
        }
    }

    #[test]
    fn reads_saved_mcp_servers_and_hides_their_secret_values_from_debug_output() {
        let directory = TestDirectory::create("settings-mcp");
        let path = directory.create_file("settings.json", get_complete_settings().to_string());

        let settings = load_settings_file(&path).expect("settings with MCP servers");

        assert_eq!(
            get_settings_json(&settings)["mcp"],
            get_complete_settings()["mcp"]
        );
        let debug_output = format!("{settings:?}");
        assert!(
            !debug_output.contains("env-synthetic-value"),
            "{debug_output}"
        );
        assert!(
            !debug_output.contains("header-synthetic-value"),
            "{debug_output}"
        );
    }

    /// Checks that loading reads the saved email group, the person's account
    /// and Lys's, and both passwords as stored, and that the settings'
    /// `Debug` output holds none of either account's address, name, IMAP
    /// host, or password.
    #[test]
    fn reads_the_saved_email_accounts_and_hides_them_and_their_passwords_from_debug_output() {
        let directory = TestDirectory::create("settings-email");
        let path = directory.create_file("settings.json", get_complete_settings().to_string());

        let settings = load_settings_file(&path).expect("settings with an email account");

        let settings_json = get_settings_json(&settings);
        assert_eq!(settings_json["email"], get_complete_settings()["email"]);
        assert_eq!(
            settings_json["secrets"]["emailPassword"],
            json!("email-synthetic-password")
        );
        assert_eq!(
            settings_json["secrets"]["lysEmailPassword"],
            json!("lys-email-synthetic-password")
        );
        let debug_output = format!("{settings:?}");
        for personal in [
            "person@example.com",
            "A Person",
            "imap.example.com",
            "email-synthetic",
            "lys@example.net",
            "imap.example.net",
        ] {
            assert!(!debug_output.contains(personal), "{debug_output}");
        }
    }

    #[test]
    fn replaces_an_existing_file_and_leaves_no_temporary_file() {
        let directory = TestDirectory::create("settings-replace");
        let path = directory.create_file("settings.json", "{}");
        let source_path = directory.create_file("source.json", get_complete_settings().to_string());
        let settings = load_settings_file(&source_path).expect("settings for a complete file");

        save_settings_file(&settings, &path).expect("save the settings");

        assert_eq!(read_settings_json(&path), get_complete_settings());
        assert!(list_temporary_file_names(directory.path()).is_empty());
    }

    #[test]
    fn names_a_different_temporary_file_beside_the_settings_file_for_every_save() {
        let directory = TestDirectory::create("settings-temporary-names");
        let path = directory.path().join("settings.json");

        let first = build_temporary_path(&path);
        let second = build_temporary_path(&path);

        assert_ne!(first, second);
        for temporary_path in [first, second] {
            assert_eq!(temporary_path.parent(), Some(directory.path()));
            let name = temporary_path
                .file_name()
                .expect("a file name")
                .to_string_lossy()
                .into_owned();
            assert!(
                name.starts_with(&format!("settings.json.{}.", std::process::id())),
                "{name}"
            );
            assert!(name.ends_with(".tmp"), "{name}");
        }
    }

    #[test]
    fn recognizes_every_temporary_file_name_a_save_writes() {
        let path = Path::new("/nonexistent/lys/settings.json");

        for _ in 0..3 {
            let temporary_path = build_temporary_path(path);
            let name = temporary_path.file_name().expect("a file name");

            assert!(
                is_temporary_file_name(name, OsStr::new("settings.json")),
                "{}",
                name.to_string_lossy()
            );
        }
        assert!(!is_temporary_file_name(
            OsStr::new("settings.json"),
            OsStr::new("settings.json")
        ));
    }

    /// Names that the host and the backend's tool call policy must judge
    /// alike as leftover copies of the settings file; the policy's tests read
    /// the same file.
    const SHARED_COPY_NAME_CASES: &str =
        include_str!("../../../../packages/share/test/fixtures/settings-file-copy-names.json");

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    /// One case of the shared copy names.
    struct SharedCopyNameCase {
        /// What the case checks.
        case: String,
        /// One file name, beside a settings file named `settings.json`.
        name: String,
        /// Whether the name is that of a copy a stopped save left.
        copy: bool,
    }

    #[test]
    fn judges_the_shared_copy_names_as_the_backend_policy_does() {
        let cases: Vec<SharedCopyNameCase> =
            serde_json::from_str(SHARED_COPY_NAME_CASES).expect("the shared copy names parse");
        let mismatches: Vec<String> = cases
            .into_iter()
            .filter(|name_case| {
                is_temporary_file_name(OsStr::new(&name_case.name), OsStr::new("settings.json"))
                    != name_case.copy
            })
            .map(|name_case| name_case.case)
            .collect();

        assert_eq!(mismatches, Vec::<String>::new());
    }

    #[test]
    fn leaves_the_temporary_files_of_other_saves_untouched() {
        let directory = TestDirectory::create("settings-other-saves");
        let path = directory.create_file("settings.json", "{}");
        let fixed_name = directory.create_file("settings.json.tmp", "an older host's save");
        // Process id 1 is the operating system's first process, never this test's.
        let other_process = directory.create_file("settings.json.1.0.tmp", "another host's save");
        let source_path = directory.create_file("source.json", get_complete_settings().to_string());
        let settings = load_settings_file(&source_path).expect("settings for a complete file");

        save_settings_file(&settings, &path).expect("save the settings");

        assert_eq!(read_settings_json(&path), get_complete_settings());
        assert_eq!(
            fs::read_to_string(&fixed_name).expect("read the older host's file"),
            "an older host's save"
        );
        assert_eq!(
            fs::read_to_string(&other_process).expect("read the other host's file"),
            "another host's save"
        );
    }

    #[test]
    fn removes_its_temporary_file_when_the_replacement_fails() {
        let directory = TestDirectory::create("settings-rename-fails");
        let path = directory.create_subdirectory("settings.json");
        directory.create_file("settings.json/kept.txt", "kept");
        let source_path = directory.create_file("source.json", get_complete_settings().to_string());
        let settings = load_settings_file(&source_path).expect("settings for a complete file");

        let failure = save_settings_file(&settings, &path).expect_err("a directory at the path");

        assert!(failure.starts_with("Failed to write "), "{failure}");
        assert!(list_temporary_file_names(directory.path()).is_empty());
        assert_eq!(
            fs::read_to_string(path.join("kept.txt")).expect("read the kept file"),
            "kept"
        );
    }

    #[test]
    fn creating_a_temporary_file_refuses_an_existing_file_without_changing_it() {
        let directory = TestDirectory::create("settings-temporary-taken");
        let taken = directory.create_file("settings.json.tmp", "another save's contents");

        let failure = create_owner_only_file(&taken).expect_err("an existing file");

        assert_eq!(failure.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            fs::read_to_string(&taken).expect("read the existing file"),
            "another save's contents"
        );
    }

    #[cfg(unix)]
    #[test]
    fn creating_a_temporary_file_never_follows_a_symbolic_link() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let directory = TestDirectory::create("settings-temporary-link");
        let target = directory.create_file("target.txt", "the link's target");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).expect("widen the target");
        let link = directory.path().join("settings.json.tmp");
        symlink(&target, &link).expect("create the link");

        let failure = create_owner_only_file(&link).expect_err("an existing link");

        assert_eq!(failure.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            fs::read_to_string(&target).expect("read the target"),
            "the link's target"
        );
        let mode = fs::metadata(&target)
            .expect("read metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o644);
    }

    #[cfg(unix)]
    #[test]
    fn saved_settings_are_readable_only_by_their_owner() {
        use std::os::unix::fs::PermissionsExt;

        let directory = TestDirectory::create("settings-permissions");
        let path = directory.create_file("settings.json", "{}");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("widen the file");
        let source_path = directory.create_file("source.json", get_complete_settings().to_string());
        let settings = load_settings_file(&source_path).expect("settings for a complete file");

        save_settings_file(&settings, &path).expect("save the settings");

        let mode = fs::metadata(&path)
            .expect("read metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn a_created_settings_file_is_readable_only_by_its_owner() {
        use std::os::unix::fs::PermissionsExt;

        let directory = TestDirectory::create("settings-created-permissions");
        let path = directory.path().join("settings.json");

        load_settings_file(&path).expect("settings for a missing file");

        let mode = fs::metadata(&path)
            .expect("read metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn saving_does_not_create_a_missing_parent_directory() {
        let directory = TestDirectory::create("settings-save-missing-home");
        let source_path = directory.create_file("source.json", get_complete_settings().to_string());
        let settings = load_settings_file(&source_path).expect("settings for a complete file");
        let saved_path = directory.path().join("missing").join("settings.json");

        let failure = save_settings_file(&settings, &saved_path).expect_err("a missing directory");

        assert!(failure.starts_with("Failed to write "), "{failure}");
        assert!(!saved_path.exists());
    }
}
