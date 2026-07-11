use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow};
use clap::{ArgAction, Parser, Subcommand};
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

        /// Do not update model_provider in .codex/agents/*.toml.
        #[arg(long = "no-agent-providers", action = ArgAction::SetTrue)]
        no_agent_providers: bool,
    },
    /// Remove a provider interactively.
    Remove {
        /// Remove directly without the interactive picker.
        #[arg(long)]
        provider: Option<String>,

        /// Do not update model_provider in .codex/agents/*.toml.
        #[arg(long = "no-agent-providers", action = ArgAction::SetTrue)]
        no_agent_providers: bool,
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
    let agents_dir = codex_home.join("agents");

    match cli.command {
        Command::Add => add_provider_flow(&config_path, &key_store_path),
        Command::Use {
            profile,
            provider,
            no_agent_providers,
        } => use_provider_flow(
            &config_path,
            &key_store_path,
            &auth_path,
            &agents_dir,
            profile,
            provider,
            !no_agent_providers,
        ),
        Command::Remove {
            provider,
            no_agent_providers,
        } => remove_provider_flow(
            &config_path,
            &key_store_path,
            &auth_path,
            &agents_dir,
            provider,
            !no_agent_providers,
        ),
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
    agents_dir: &Path,
    profile: Option<String>,
    provider: Option<String>,
    update_agent_providers: bool,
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

    let agent_provider_updates = if update_agent_providers {
        load_agent_provider_updates(agents_dir, &provider_id)?
    } else {
        Vec::new()
    };

    set_active_provider(&mut config, &provider_id, profile.as_deref())?;
    write_config(config_path, &config)?;
    write_agent_provider_updates(&agent_provider_updates)?;
    write_active_auth(auth_path, &api_key)?;
    Ok(())
}

fn remove_provider_flow(
    config_path: &Path,
    key_store_path: &Path,
    auth_path: &Path,
    agents_dir: &Path,
    provider: Option<String>,
    update_agent_providers: bool,
) -> Result<()> {
    let mut config = load_or_new(config_path)?;

    let provider_id = match provider {
        Some(provider) => provider,
        None => choose_provider(&config)?,
    };

    if !has_provider(&config, &provider_id) {
        return Err(anyhow!("provider '{}' does not exist", provider_id));
    }

    let was_active = active_provider(&config).as_deref() == Some(provider_id.as_str());

    let agent_provider_updates = if update_agent_providers {
        load_agent_provider_removals(agents_dir, &provider_id)?
    } else {
        Vec::new()
    };

    remove_provider(&mut config, &provider_id);
    clear_provider_references(&mut config, &provider_id);

    write_config(config_path, &config)?;
    write_agent_provider_updates(&agent_provider_updates)?;
    remove_provider_key(key_store_path, &provider_id)?;

    if was_active {
        clear_active_auth(auth_path)?;
        println!(
            "Removed active provider {} (cleared current provider settings)",
            provider_id
        );
    } else {
        println!("Removed provider {}", provider_id);
    }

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

fn remove_provider(doc: &mut DocumentMut, provider_id: &str) {
    if let Some(providers) = doc.get_mut("model_providers").and_then(Item::as_table_mut) {
        providers.remove(provider_id);
        if providers.is_empty() {
            doc.as_table_mut().remove("model_providers");
        }
    }
}

fn clear_provider_references(doc: &mut DocumentMut, provider_id: &str) {
    if active_provider(doc).as_deref() == Some(provider_id) {
        doc.as_table_mut().remove("model_provider");
    }

    let Some(profiles) = doc.get_mut("profiles").and_then(Item::as_table_mut) else {
        return;
    };

    let profile_names: Vec<String> = profiles.iter().map(|(key, _)| key.to_string()).collect();
    for profile_name in profile_names {
        let Some(profile_table) = profiles.get_mut(&profile_name).and_then(Item::as_table_mut)
        else {
            continue;
        };

        let references_provider = profile_table
            .get("model_provider")
            .and_then(Item::as_value)
            .and_then(Value::as_str)
            == Some(provider_id);

        if references_provider {
            profile_table.remove("model_provider");
        }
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

fn remove_provider_key(path: &Path, provider_id: &str) -> Result<()> {
    let mut keys = load_provider_keys(path)?;
    if keys.remove(provider_id).is_some() {
        write_provider_keys(path, &keys)?;
    }
    Ok(())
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

fn clear_active_auth(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }

    let mut auth = load_auth(path)?;
    auth.remove("OPENAI_API_KEY");
    if auth
        .get("auth_mode")
        .and_then(JsonValue::as_str)
        .is_some_and(|mode| mode == "apikey")
    {
        auth.remove("auth_mode");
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

#[derive(Debug)]
struct AgentProviderUpdate {
    path: PathBuf,
    doc: DocumentMut,
}

fn load_agent_provider_updates(
    agents_dir: &Path,
    provider_id: &str,
) -> Result<Vec<AgentProviderUpdate>> {
    if !agents_dir.exists() {
        return Ok(Vec::new());
    }

    let mut agent_paths = Vec::new();
    for entry in fs::read_dir(agents_dir)
        .with_context(|| format!("failed to read agents directory {}", agents_dir.display()))?
    {
        let path = entry
            .with_context(|| format!("failed to read entry in {}", agents_dir.display()))?
            .path();
        if path.is_file() && is_toml_file(&path) {
            agent_paths.push(path);
        }
    }
    agent_paths.sort();

    let mut updates = Vec::new();
    for path in agent_paths {
        let contents = fs::read_to_string(&path)
            .with_context(|| format!("failed to read agent config {}", path.display()))?;
        let mut doc = contents
            .parse::<DocumentMut>()
            .with_context(|| format!("failed to parse TOML in agent config {}", path.display()))?;

        if doc.get("model_provider").and_then(Item::as_value).is_some() {
            doc["model_provider"] = value(provider_id.to_string());
            updates.push(AgentProviderUpdate { path, doc });
        }
    }

    Ok(updates)
}

fn load_agent_provider_removals(
    agents_dir: &Path,
    provider_id: &str,
) -> Result<Vec<AgentProviderUpdate>> {
    if !agents_dir.exists() {
        return Ok(Vec::new());
    }

    let mut agent_paths = Vec::new();
    for entry in fs::read_dir(agents_dir)
        .with_context(|| format!("failed to read agents directory {}", agents_dir.display()))?
    {
        let path = entry
            .with_context(|| format!("failed to read entry in {}", agents_dir.display()))?
            .path();
        if path.is_file() && is_toml_file(&path) {
            agent_paths.push(path);
        }
    }
    agent_paths.sort();

    let mut updates = Vec::new();
    for path in agent_paths {
        let contents = fs::read_to_string(&path)
            .with_context(|| format!("failed to read agent config {}", path.display()))?;
        let mut doc = contents
            .parse::<DocumentMut>()
            .with_context(|| format!("failed to parse TOML in agent config {}", path.display()))?;

        let references_provider = doc
            .get("model_provider")
            .and_then(Item::as_value)
            .and_then(Value::as_str)
            == Some(provider_id);

        if references_provider {
            doc.as_table_mut().remove("model_provider");
            updates.push(AgentProviderUpdate { path, doc });
        }
    }

    Ok(updates)
}

fn write_agent_provider_updates(updates: &[AgentProviderUpdate]) -> Result<()> {
    for update in updates {
        fs::write(&update.path, update.doc.to_string())
            .with_context(|| format!("failed to write agent config {}", update.path.display()))?;
    }
    Ok(())
}

fn is_toml_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("toml"))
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
    fn parses_no_agent_providers_flag() {
        let cli = Cli::try_parse_from(["cxs", "use", "--provider", "beta", "--no-agent-providers"])
            .unwrap();

        match cli.command {
            Command::Use {
                provider,
                no_agent_providers,
                ..
            } => {
                assert_eq!(provider.as_deref(), Some("beta"));
                assert!(no_agent_providers);
            }
            _ => panic!("expected use command"),
        }
    }

    #[test]
    fn prepares_agent_provider_updates_only_when_model_provider_exists() {
        let agents_dir = unique_temp_path("agents-update");
        let _ = fs::remove_dir_all(&agents_dir);
        fs::create_dir_all(&agents_dir).unwrap();

        let agent_with_provider = agents_dir.join("coder.toml");
        let agent_without_provider = agents_dir.join("reviewer.toml");
        let ignored_file = agents_dir.join("notes.txt");
        fs::write(
            &agent_with_provider,
            "name = 'coder'\nmodel_provider = 'alpha'\nmodel = 'gpt-5'\n",
        )
        .unwrap();
        fs::write(
            &agent_without_provider,
            "name = 'reviewer'\nmodel = 'gpt-5'\n",
        )
        .unwrap();
        fs::write(&ignored_file, "model_provider = 'alpha'\n").unwrap();

        let updates = load_agent_provider_updates(&agents_dir, "beta").unwrap();
        assert_eq!(updates.len(), 1);
        write_agent_provider_updates(&updates).unwrap();

        let updated_agent = load_or_new(&agent_with_provider).unwrap();
        assert_eq!(updated_agent["model_provider"].as_str(), Some("beta"));

        let untouched_agent = fs::read_to_string(&agent_without_provider).unwrap();
        assert!(!untouched_agent.contains("model_provider"));
        let ignored_contents = fs::read_to_string(&ignored_file).unwrap();
        assert_eq!(ignored_contents, "model_provider = 'alpha'\n");

        let _ = fs::remove_dir_all(agents_dir);
    }

    #[test]
    fn use_flow_updates_agent_providers_by_default() {
        let root = unique_temp_path("use-flow-default");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("agents")).unwrap();
        let config_path = root.join("config.toml");
        let key_store_path = root.join("keys.json");
        let auth_path = root.join("auth.json");
        let agent_path = root.join("agents").join("executor.toml");

        fs::write(&config_path, provider_config()).unwrap();
        fs::write(
            &agent_path,
            "name = 'executor'\nmodel_provider = 'alpha'\nmodel = 'gpt-5'\n",
        )
        .unwrap();
        upsert_provider_key(&key_store_path, "beta", "beta-key").unwrap();

        use_provider_flow(
            &config_path,
            &key_store_path,
            &auth_path,
            &root.join("agents"),
            None,
            Some("beta".to_string()),
            true,
        )
        .unwrap();

        let config = load_or_new(&config_path).unwrap();
        assert_eq!(config["model_provider"].as_str(), Some("beta"));
        let agent = load_or_new(&agent_path).unwrap();
        assert_eq!(agent["model_provider"].as_str(), Some("beta"));
        let auth = load_auth(&auth_path).unwrap();
        assert_eq!(auth["OPENAI_API_KEY"].as_str(), Some("beta-key"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn use_flow_can_skip_agent_provider_updates() {
        let root = unique_temp_path("use-flow-skip-agents");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("agents")).unwrap();
        let config_path = root.join("config.toml");
        let key_store_path = root.join("keys.json");
        let auth_path = root.join("auth.json");
        let agent_path = root.join("agents").join("executor.toml");

        fs::write(&config_path, provider_config()).unwrap();
        fs::write(
            &agent_path,
            "name = 'executor'\nmodel_provider = 'alpha'\nmodel = 'gpt-5'\n",
        )
        .unwrap();
        upsert_provider_key(&key_store_path, "beta", "beta-key").unwrap();

        use_provider_flow(
            &config_path,
            &key_store_path,
            &auth_path,
            &root.join("agents"),
            None,
            Some("beta".to_string()),
            false,
        )
        .unwrap();

        let config = load_or_new(&config_path).unwrap();
        assert_eq!(config["model_provider"].as_str(), Some("beta"));
        let agent = load_or_new(&agent_path).unwrap();
        assert_eq!(agent["model_provider"].as_str(), Some("alpha"));
        let auth = load_auth(&auth_path).unwrap();
        assert_eq!(auth["OPENAI_API_KEY"].as_str(), Some("beta-key"));

        let _ = fs::remove_dir_all(root);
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

    #[test]
    fn removes_provider_and_clears_references() {
        let mut doc = r#"
model_provider = 'alpha'

[model_providers.alpha]
name = 'Alpha'
base_url = 'https://alpha'
requires_openai_auth = true

[model_providers.beta]
name = 'Beta'
base_url = 'https://beta'
requires_openai_auth = true

[profiles.default]
model_provider = 'alpha'

[profiles.other]
model_provider = 'beta'
"#
        .parse::<DocumentMut>()
        .unwrap();

        remove_provider(&mut doc, "alpha");
        clear_provider_references(&mut doc, "alpha");

        assert!(!has_provider(&doc, "alpha"));
        assert!(has_provider(&doc, "beta"));
        assert!(doc.get("model_provider").is_none());
        assert!(
            doc["profiles"]["default"]
                .as_table()
                .unwrap()
                .get("model_provider")
                .is_none()
        );
        assert_eq!(
            doc["profiles"]["other"]["model_provider"].as_str(),
            Some("beta")
        );
    }

    #[test]
    fn remove_flow_deletes_inactive_provider() {
        let root = unique_temp_path("remove-flow-inactive");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("agents")).unwrap();
        let config_path = root.join("config.toml");
        let key_store_path = root.join("keys.json");
        let auth_path = root.join("auth.json");
        let agent_path = root.join("agents").join("executor.toml");

        fs::write(&config_path, provider_config()).unwrap();
        fs::write(
            &agent_path,
            "name = 'executor'\nmodel_provider = 'beta'\nmodel = 'gpt-5'\n",
        )
        .unwrap();
        upsert_provider_key(&key_store_path, "alpha", "alpha-key").unwrap();
        upsert_provider_key(&key_store_path, "beta", "beta-key").unwrap();
        write_active_auth(&auth_path, "alpha-key").unwrap();

        remove_provider_flow(
            &config_path,
            &key_store_path,
            &auth_path,
            &root.join("agents"),
            Some("beta".to_string()),
            true,
        )
        .unwrap();

        let config = load_or_new(&config_path).unwrap();
        assert!(!has_provider(&config, "beta"));
        assert!(has_provider(&config, "alpha"));
        assert_eq!(config["model_provider"].as_str(), Some("alpha"));
        assert_eq!(provider_key(&key_store_path, "beta").unwrap(), None);
        assert_eq!(
            provider_key(&key_store_path, "alpha").unwrap(),
            Some("alpha-key".to_string())
        );
        let agent = load_or_new(&agent_path).unwrap();
        assert!(agent.get("model_provider").is_none());
        let auth = load_auth(&auth_path).unwrap();
        assert_eq!(auth["OPENAI_API_KEY"].as_str(), Some("alpha-key"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn remove_flow_clears_active_provider_settings() {
        let root = unique_temp_path("remove-flow-active");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("agents")).unwrap();
        let config_path = root.join("config.toml");
        let key_store_path = root.join("keys.json");
        let auth_path = root.join("auth.json");
        let agent_path = root.join("agents").join("executor.toml");

        fs::write(
            &config_path,
            r#"
model_provider = 'alpha'

[model_providers.alpha]
name = 'Alpha'
base_url = 'https://alpha'
requires_openai_auth = true

[model_providers.beta]
name = 'Beta'
base_url = 'https://beta'
requires_openai_auth = true

[profiles.default]
model_provider = 'alpha'
"#,
        )
        .unwrap();
        fs::write(
            &agent_path,
            "name = 'executor'\nmodel_provider = 'alpha'\nmodel = 'gpt-5'\n",
        )
        .unwrap();
        upsert_provider_key(&key_store_path, "alpha", "alpha-key").unwrap();
        upsert_provider_key(&key_store_path, "beta", "beta-key").unwrap();
        write_active_auth(&auth_path, "alpha-key").unwrap();

        remove_provider_flow(
            &config_path,
            &key_store_path,
            &auth_path,
            &root.join("agents"),
            Some("alpha".to_string()),
            true,
        )
        .unwrap();

        let config = load_or_new(&config_path).unwrap();
        assert!(!has_provider(&config, "alpha"));
        assert!(has_provider(&config, "beta"));
        assert!(config.get("model_provider").is_none());
        assert!(
            config["profiles"]["default"]
                .as_table()
                .unwrap()
                .get("model_provider")
                .is_none()
        );
        assert_eq!(provider_key(&key_store_path, "alpha").unwrap(), None);
        assert_eq!(
            provider_key(&key_store_path, "beta").unwrap(),
            Some("beta-key".to_string())
        );
        let agent = load_or_new(&agent_path).unwrap();
        assert!(agent.get("model_provider").is_none());
        let auth = load_auth(&auth_path).unwrap();
        assert!(auth.get("OPENAI_API_KEY").is_none());
        assert!(auth.get("auth_mode").is_none());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn remove_flow_can_skip_agent_provider_updates() {
        let root = unique_temp_path("remove-flow-skip-agents");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("agents")).unwrap();
        let config_path = root.join("config.toml");
        let key_store_path = root.join("keys.json");
        let auth_path = root.join("auth.json");
        let agent_path = root.join("agents").join("executor.toml");

        fs::write(&config_path, provider_config()).unwrap();
        fs::write(
            &agent_path,
            "name = 'executor'\nmodel_provider = 'beta'\nmodel = 'gpt-5'\n",
        )
        .unwrap();
        upsert_provider_key(&key_store_path, "beta", "beta-key").unwrap();

        remove_provider_flow(
            &config_path,
            &key_store_path,
            &auth_path,
            &root.join("agents"),
            Some("beta".to_string()),
            false,
        )
        .unwrap();

        let agent = load_or_new(&agent_path).unwrap();
        assert_eq!(agent["model_provider"].as_str(), Some("beta"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn parses_remove_command() {
        let cli = Cli::try_parse_from([
            "cxs",
            "remove",
            "--provider",
            "beta",
            "--no-agent-providers",
        ])
        .unwrap();

        match cli.command {
            Command::Remove {
                provider,
                no_agent_providers,
            } => {
                assert_eq!(provider.as_deref(), Some("beta"));
                assert!(no_agent_providers);
            }
            _ => panic!("expected remove command"),
        }
    }

    fn unique_temp_path(file_name: &str) -> PathBuf {
        env::temp_dir().join(format!("cxs-test-{}-{}", std::process::id(), file_name))
    }

    fn provider_config() -> &'static str {
        r#"
model_provider = 'alpha'

[model_providers.alpha]
name = 'Alpha'
base_url = 'https://alpha'
requires_openai_auth = true

[model_providers.beta]
name = 'Beta'
base_url = 'https://beta'
requires_openai_auth = true
"#
    }
}
