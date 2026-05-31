use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow};
use clap::{Parser, Subcommand};
use inquire::{Password, PasswordDisplayMode, Select, Text};
use serde_json::{Map, Value as JsonValue};
use toml_edit::{DocumentMut, Item, Table, Value, value};

#[derive(Parser, Debug)]
#[command(name = "cxs", version, about = "Switch Codex CLI providers")]
struct Cli {
    #[command(subcommand)]
    command: Command,

    /// Override config path.
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    /// Override provider key store path.
    #[arg(long, global = true)]
    keys: Option<PathBuf>,

    /// Override Codex auth path.
    #[arg(long, global = true)]
    auth: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Add a provider interactively.
    Add,
    /// Switch the active provider interactively.
    Use {
        /// Also update a profile's provider setting.
        #[arg(long)]
        profile: Option<String>,

        /// Switch directly without the interactive picker.
        #[arg(long)]
        provider: Option<String>,
    },
    /// List configured providers.
    List,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Provider {
    id: String,
    name: String,
    base_url: String,
    wire_api: Option<String>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let config_path = cli.config.unwrap_or_else(default_config_path);
    let codex_home = config_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(default_codex_home);
    let key_store_path = cli
        .keys
        .unwrap_or_else(|| codex_home.join("cxs-provider-keys.json"));
    let auth_path = cli.auth.unwrap_or_else(|| codex_home.join("auth.json"));

    match cli.command {
        Command::Add => add_provider_flow(&config_path, &key_store_path),
        Command::Use { profile, provider } => {
            use_provider_flow(&config_path, &key_store_path, &auth_path, profile, provider)
        }
        Command::List => list_providers(&config_path),
    }
}

fn add_provider_flow(config_path: &Path, key_store_path: &Path) -> Result<()> {
    let mut config = load_or_new(config_path)?;
    let provider = prompt_provider(None)?;
    let api_key = prompt_api_key(&provider.id)?;

    upsert_provider(&mut config, &provider);
    write_config(config_path, &config)?;
    upsert_provider_key(key_store_path, &provider.id, &api_key)?;

    println!("Added provider {}", provider.id);
    Ok(())
}

fn use_provider_flow(
    config_path: &Path,
    key_store_path: &Path,
    auth_path: &Path,
    profile: Option<String>,
    provider: Option<String>,
) -> Result<()> {
    let mut config = load_or_new(config_path)?;

    let provider_id = match provider {
        Some(provider) => provider,
        None => choose_provider(&config)?,
    };

    if !has_provider(&config, &provider_id) {
        return Err(anyhow!("provider '{}' does not exist", provider_id));
    }

    let api_key = provider_key(key_store_path, &provider_id)?.ok_or_else(|| {
        anyhow!(
            "provider '{}' has no saved API key in {}",
            provider_id,
            key_store_path.display()
        )
    })?;

    set_active_provider(&mut config, &provider_id, profile.as_deref())?;
    write_config(config_path, &config)?;
    write_active_auth(auth_path, &api_key)?;
    Ok(())
}

fn list_providers(config_path: &Path) -> Result<()> {
    let config = load_or_new(config_path)?;
    let active = active_provider(&config);
    let providers = provider_ids(&config);

    if providers.is_empty() {
        println!("No providers configured.");
        return Ok(());
    }

    for id in providers {
        if active.as_deref() == Some(id.as_str()) {
            println!("* {} (current)", id);
        } else {
            println!("  {}", id);
        }
    }

    Ok(())
}

fn default_config_path() -> PathBuf {
    default_codex_home().join("config.toml")
}

fn default_codex_home() -> PathBuf {
    let home = env::var_os("USERPROFILE").expect("USERPROFILE is required on Windows");
    PathBuf::from(home).join(".codex")
}

fn load_or_new(path: &Path) -> Result<DocumentMut> {
    if !path.exists() {
        return Ok(DocumentMut::new());
    }

    let contents = fs::read_to_string(path)
        .with_context(|| format!("failed to read config file {}", path.display()))?;
    contents
        .parse::<DocumentMut>()
        .with_context(|| format!("failed to parse TOML in {}", path.display()))
}

fn write_config(path: &Path, doc: &DocumentMut) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    fs::write(path, doc.to_string())
        .with_context(|| format!("failed to write config file {}", path.display()))
}

fn prompt_provider(existing: Option<&Provider>) -> Result<Provider> {
    let id = Text::new("Provider id")
        .with_initial_value(existing.map(|p| p.id.as_str()).unwrap_or_default())
        .prompt()
        .context("failed to read provider id")?;

    let name = Text::new("Provider name")
        .with_initial_value(existing.map(|p| p.name.as_str()).unwrap_or_default())
        .prompt()
        .context("failed to read provider name")?;

    let base_url = Text::new("Base URL")
        .with_initial_value(existing.map(|p| p.base_url.as_str()).unwrap_or_default())
        .prompt()
        .context("failed to read base URL")?;

    let wire_api = choose_wire_api(existing.and_then(|p| p.wire_api.as_deref()))?;

    Ok(Provider {
        id,
        name,
        base_url,
        wire_api,
    })
}

fn prompt_api_key(provider_id: &str) -> Result<String> {
    Password::new(&format!("API key for provider '{}'", provider_id))
        .with_display_mode(PasswordDisplayMode::Masked)
        .without_confirmation()
        .prompt()
        .context("failed to read API key")
}

fn choose_wire_api(existing: Option<&str>) -> Result<Option<String>> {
    let options = vec!["responses", "chat", "unset"];
    let default_index = existing
        .and_then(|value| options.iter().position(|option| *option == value))
        .unwrap_or(0);

    let selected = Select::new("Wire API", options)
        .with_starting_cursor(default_index)
        .prompt()
        .context("failed to select wire API")?;

    if selected == "unset" {
        Ok(None)
    } else {
        Ok(Some(selected.to_string()))
    }
}

fn upsert_provider(doc: &mut DocumentMut, provider: &Provider) {
    let providers = ensure_table(doc, "model_providers");
    let provider_table = providers
        .entry(&provider.id)
        .or_insert(Item::Table(Table::new()))
        .as_table_mut()
        .expect("provider table");

    provider_table["name"] = value(provider.name.clone());
    provider_table["base_url"] = value(provider.base_url.clone());
    provider_table["requires_openai_auth"] = value(true);
    if let Some(wire_api) = &provider.wire_api {
        provider_table["wire_api"] = value(wire_api.clone());
    } else {
        provider_table.remove("wire_api");
    }
}

fn load_provider_keys(path: &Path) -> Result<BTreeMap<String, String>> {
    if !path.exists() {
        return Ok(BTreeMap::new());
    }

    let contents = fs::read_to_string(path)
        .with_context(|| format!("failed to read provider key store {}", path.display()))?;
    serde_json::from_str(&contents)
        .with_context(|| format!("failed to parse JSON in {}", path.display()))
}

fn write_provider_keys(path: &Path, keys: &BTreeMap<String, String>) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }

    let contents = serde_json::to_string_pretty(keys).context("failed to serialize keys")?;
    fs::write(path, format!("{}\n", contents))
        .with_context(|| format!("failed to write provider key store {}", path.display()))
}

fn upsert_provider_key(path: &Path, provider_id: &str, api_key: &str) -> Result<()> {
    let mut keys = load_provider_keys(path)?;
    keys.insert(provider_id.to_string(), api_key.to_string());
    write_provider_keys(path, &keys)
}

fn provider_key(path: &Path, provider_id: &str) -> Result<Option<String>> {
    Ok(load_provider_keys(path)?.get(provider_id).cloned())
}

fn write_active_auth(path: &Path, api_key: &str) -> Result<()> {
    let mut auth = load_auth(path)?;
    auth.insert(
        "auth_mode".to_string(),
        JsonValue::String("apikey".to_string()),
    );
    auth.insert(
        "OPENAI_API_KEY".to_string(),
        JsonValue::String(api_key.to_string()),
    );

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }

    let contents =
        serde_json::to_string_pretty(&auth).context("failed to serialize Codex auth file")?;
    fs::write(path, format!("{}\n", contents))
        .with_context(|| format!("failed to write Codex auth file {}", path.display()))
}

fn load_auth(path: &Path) -> Result<Map<String, JsonValue>> {
    if !path.exists() {
        return Ok(Map::new());
    }

    let contents = fs::read_to_string(path)
        .with_context(|| format!("failed to read Codex auth file {}", path.display()))?;
    serde_json::from_str(&contents)
        .with_context(|| format!("failed to parse JSON in {}", path.display()))
}

fn set_active_provider(
    doc: &mut DocumentMut,
    provider_id: &str,
    profile: Option<&str>,
) -> Result<()> {
    doc["model_provider"] = value(provider_id.to_string());
    if let Some(profile_name) = profile {
        let profiles = ensure_table(doc, "profiles");
        let profile_table = profiles
            .entry(profile_name)
            .or_insert(Item::Table(Table::new()))
            .as_table_mut()
            .expect("profile table");
        profile_table["model_provider"] = value(provider_id.to_string());
    }
    Ok(())
}

fn choose_provider(doc: &DocumentMut) -> Result<String> {
    let providers = provider_ids(doc);
    if providers.is_empty() {
        return Err(anyhow!("no providers configured"));
    }
    let active = active_provider(doc);
    let display_providers: Vec<String> = providers
        .iter()
        .map(|provider| {
            if active.as_deref() == Some(provider.as_str()) {
                format!("{provider} (current)")
            } else {
                provider.clone()
            }
        })
        .collect();
    let default_index = active
        .and_then(|active| providers.iter().position(|provider| provider == &active))
        .unwrap_or(0);

    let selected = Select::new("Select provider", display_providers)
        .with_starting_cursor(default_index)
        .prompt()
        .context("failed to select provider")?;
    Ok(selected
        .strip_suffix(" (current)")
        .unwrap_or(selected.as_str())
        .to_string())
}

fn provider_ids(doc: &DocumentMut) -> Vec<String> {
    doc.get("model_providers")
        .and_then(Item::as_table)
        .map(|table| table.iter().map(|(key, _)| key.to_string()).collect())
        .unwrap_or_default()
}

fn active_provider(doc: &DocumentMut) -> Option<String> {
    doc.get("model_provider")
        .and_then(Item::as_value)
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn has_provider(doc: &DocumentMut, provider_id: &str) -> bool {
    doc.get("model_providers")
        .and_then(Item::as_table)
        .and_then(|table| table.get(provider_id))
        .is_some()
}

fn ensure_table<'a>(doc: &'a mut DocumentMut, key: &str) -> &'a mut Table {
    if !doc.as_table().contains_key(key) || !doc[key].is_table() {
        doc[key] = Item::Table(Table::new());
    }
    doc[key].as_table_mut().expect("table")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_provider_ids_and_active_provider() {
        let doc = r#"
model_provider = 'alpha'

[model_providers.alpha]
name = 'Alpha'
base_url = 'https://alpha'
env_key = 'ALPHA_KEY'
requires_openai_auth = true

[model_providers.beta]
name = 'Beta'
base_url = 'https://beta'
env_key = 'BETA_KEY'
requires_openai_auth = true
"#
        .parse::<DocumentMut>()
        .unwrap();

        assert_eq!(
            provider_ids(&doc),
            vec!["alpha".to_string(), "beta".to_string()]
        );
        assert_eq!(active_provider(&doc), Some("alpha".to_string()));
    }

    #[test]
    fn upserts_provider_without_touching_unrelated_fields() {
        let mut doc = r#"
app_name = 'codex'
"#
        .parse::<DocumentMut>()
        .unwrap();

        let provider = Provider {
            id: "alpha".to_string(),
            name: "Alpha".to_string(),
            base_url: "https://alpha".to_string(),
            wire_api: Some("responses".to_string()),
        };

        upsert_provider(&mut doc, &provider);
        assert!(doc["app_name"].is_str());
        assert_eq!(
            doc["model_providers"]["alpha"]["name"].as_str(),
            Some("Alpha")
        );
        assert_eq!(
            doc["model_providers"]["alpha"]["wire_api"].as_str(),
            Some("responses")
        );
        assert_eq!(
            doc["model_providers"]["alpha"]["requires_openai_auth"].as_bool(),
            Some(true)
        );
        assert!(doc["model_providers"]["alpha"].get("env_key").is_none());
    }

    #[test]
    fn switches_active_provider_and_profile() {
        let mut doc = r#"
model_provider = 'alpha'

[model_providers.alpha]
name = 'Alpha'
base_url = 'https://alpha'
env_key = 'ALPHA_KEY'
requires_openai_auth = true

[model_providers.beta]
name = 'Beta'
base_url = 'https://beta'
env_key = 'BETA_KEY'
requires_openai_auth = true

[profiles.default]
model_provider = 'alpha'
"#
        .parse::<DocumentMut>()
        .unwrap();

        set_active_provider(&mut doc, "beta", Some("default")).unwrap();
        assert_eq!(doc["model_provider"].as_str(), Some("beta"));
        assert_eq!(
            doc["profiles"]["default"]["model_provider"].as_str(),
            Some("beta")
        );
    }

    #[test]
    fn detects_missing_provider() {
        let doc = DocumentMut::new();
        assert!(!has_provider(&doc, "missing"));
    }

    #[test]
    fn stores_provider_keys_by_provider_id() {
        let path = unique_temp_path("provider-keys.json");

        upsert_provider_key(&path, "alpha", "alpha-key").unwrap();
        upsert_provider_key(&path, "beta", "beta-key").unwrap();

        assert_eq!(
            provider_key(&path, "alpha").unwrap(),
            Some("alpha-key".to_string())
        );
        assert_eq!(
            provider_key(&path, "beta").unwrap(),
            Some("beta-key".to_string())
        );
        assert_eq!(provider_key(&path, "missing").unwrap(), None);

        let _ = fs::remove_file(path);
    }

    #[test]
    fn writes_active_provider_key_to_auth_json() {
        let path = unique_temp_path("auth.json");

        write_active_auth(&path, "selected-key").unwrap();

        let auth = load_auth(&path).unwrap();
        assert_eq!(auth["auth_mode"].as_str(), Some("apikey"));
        assert_eq!(auth["OPENAI_API_KEY"].as_str(), Some("selected-key"));

        let _ = fs::remove_file(path);
    }

    fn unique_temp_path(file_name: &str) -> PathBuf {
        env::temp_dir().join(format!("cxs-test-{}-{}", std::process::id(), file_name))
    }
}
