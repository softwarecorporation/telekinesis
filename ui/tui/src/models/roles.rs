//! Rank only the current provider's general-purpose, tool-capable models.
use super::*;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub(crate) struct Roles {
    pub main: String,
    pub oracle: String,
    pub child: String,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Tier {
    Small,
    Balanced,
    Large,
}

fn convention(provider: &str, id: &str) -> Option<(Tier, (u16, u16))> {
    use Tier::*;
    let (version, tier) = match provider {
        "anthropic" => {
            let (tier, version) = id.strip_prefix("claude-")?.split_once('-')?;
            let version = version
                .rsplit_once('-')
                .filter(|(_, date)| date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()))
                .map_or(version, |(v, _)| v);
            (
                version,
                match tier {
                    "sonnet" => Balanced,
                    "opus" | "fable" => Large,
                    "haiku" => Small,
                    _ => return None,
                },
            )
        }
        _ => {
            let (family, tail) = id.split_once('-')?;
            let (version, suffix) = tail.split_once('-').unwrap_or((tail, ""));
            let tier = match (provider, family, suffix) {
                ("openai" | "openai-codex", "gpt", "astra" | "pro") => Large,
                ("openai" | "openai-codex", "gpt", "sol" | "") => Balanced,
                ("openai" | "openai-codex", "gpt", "luna" | "mini" | "nano" | "terra") => Small,
                ("xai", "grok", "") | ("zai" | "zai-coding-plan", "glm", "") => Balanced,
                ("xai", "grok", "fast" | "mini") | ("zai" | "zai-coding-plan", "glm", "flash") => {
                    Small
                }
                ("google", "gemini", "pro") => Large,
                ("google", "gemini", "flash") => Balanced,
                ("google", "gemini", "flash-lite") => Small,
                _ => return None,
            };
            (version, tier)
        }
    };
    let (major, minor) = version.split_once(['.', '-']).unwrap_or((version, "0"));
    if major.len() > 2
        || minor.len() > 2
        || !major
            .bytes()
            .chain(minor.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((tier, (major.parse().ok()?, minor.parse().ok()?)))
}

fn select(provider: &str, models: &[ModelInfo], catalog: &ModelsDevProvider) -> Option<Roles> {
    use Tier::*;
    let candidates: Vec<_> = models
        .iter()
        .filter_map(|info| {
            let (tier, version) = convention(provider, &info.id)?;
            let meta = catalog.models.get(&info.id);
            if !info.supports_tools
                || meta.is_some_and(|m| !m.callable_text || (m.source_capabilities && !m.tool_call))
            {
                return None;
            }
            let price = meta
                .and_then(|m| m.output_price)
                .filter(|p| *p > 0.0)
                .map(f64::to_bits);
            let preferred = !info.id.ends_with("-terra");
            Some((tier, version, preferred, price, &info.id))
        })
        .collect();
    // A missing price is not a free model. Compare prices only for equally
    // current alternatives, never across providers or generations.
    let pick = |order: [Tier; 3]| {
        let (_, _, _, _, id) =
            candidates
                .iter()
                .max_by_key(|(tier, version, preferred, price, id)| {
                    let rank = order.iter().position(|t| t == tier);
                    let cost = price.map(|p| if order[2] == Small { u64::MAX - p } else { p });
                    (rank, version.0, preferred, version.1, cost, id)
                })?;
        Some((*id).clone())
    };
    Some(Roles {
        main: pick([Small, Large, Balanced])?,
        oracle: pick([Small, Balanced, Large])?,
        child: pick([Large, Balanced, Small])?,
    })
}

async fn discover(provider: &str, live: &mut bool) -> Option<Roles> {
    use crate::providers::{oauth_provider, saved_token_async};
    use sha2::{Digest, Sha256};
    let login = match provider {
        "openai-codex" => "openai",
        "anthropic" => "claude",
        "xai" => "grok",
        "google" => "gemini",
        "openai" | "zai" | "zai-coding-plan" => "",
        _ => return None,
    };
    let target = live_models_targets(&[provider.to_string()]).pop();
    let (endpoint, token) = if let Some(target) = &target {
        (target.url.as_str(), target.key.clone())
    } else {
        (login, saved_token_async(login).await?)
    };
    // Never share defaults between accounts or custom OpenAI endpoints.
    let digest = Sha256::digest(format!("{provider}\0{endpoint}\0{token}"));
    let cache =
        dirs::cache_dir().map(|dir| dir.join(format!("telekinesis/roles-v1/{digest:x}.json")));
    if let Some(path) = &cache {
        let age = std::fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok());
        if age.is_some_and(|age| age < Duration::from_secs(MODELS_DEV_TTL)) {
            if let Some(roles) = std::fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            {
                return Some(roles);
            }
        }
    }
    let source = match provider {
        "openai-codex" => "openai",
        "zai" => "zai-coding-plan",
        _ => provider,
    };
    let listing = async {
        // A disk hit above contains only role IDs. Mark live discovery before
        // awaiting it so a timeout does not start a second wait in exec.
        *live = true;
        let models = if let Some(target) = target {
            let (_, entries) = live_entries(target, None).await;
            live_infos_with_metadata(provider, entries, &HashMap::new())
        } else if provider == "openai-codex" {
            let account = rs_ai_oauth::codex::ChatGptCodexClient::new(token.clone())
                .account_id()
                .map(str::to_owned);
            fetch_codex_models(token, account).await
        } else {
            rs_ai_oauth::fetch_models_async(oauth_provider(login)?, &token)
                .await
                .ok()?
                .into_iter()
                .map(|m| {
                    let unspecified = m.supported_parameters.is_empty();
                    let mut info = oauth_model_info(provider, m);
                    info.supports_tools |= unspecified;
                    info
                })
                .collect()
        };
        Some(models)
    };
    let public = cached_models_dev_provider(source);
    tokio::pin!(listing, public);
    // Prefer ready metadata, but never hold a completed account listing for it.
    let (models, metadata) = tokio::select! {
        biased;
        metadata = &mut public => (listing.await?, metadata),
        models = &mut listing => (models?, None),
    };
    if models.is_empty() {
        return offline(provider);
    }
    let catalog = metadata
        .or_else(|| super::read_public_cache(source).map(|c| c.provider))
        .unwrap_or_default();
    let roles = select(provider, &models, &catalog)?;
    if let Some(path) = cache {
        let _ = (|| -> std::io::Result<()> {
            let dir = path.parent().expect("role cache directory");
            std::fs::create_dir_all(dir)?;
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            serde_json::to_writer(file.as_file_mut(), &roles)?;
            file.persist(path).map_err(|e| e.error)?;
            Ok(())
        })();
    }
    Some(roles)
}

fn offline(provider: &str) -> Option<Roles> {
    use crate::model_mode::{DEFAULT_MAIN_MODEL, DEFAULT_ORACLE_MODEL, DEFAULT_SUBAGENT_MODEL};
    matches!(provider, "openai" | "openai-codex").then(|| Roles {
        main: DEFAULT_MAIN_MODEL.into(),
        oracle: DEFAULT_ORACLE_MODEL.into(),
        child: DEFAULT_SUBAGENT_MODEL.into(),
    })
}

pub(crate) fn defaults(rt: &tokio::runtime::Runtime, provider: &str) -> Option<Roles> {
    if let Ok(Some(roles)) =
        EXEC_LISTING.try_with(|listing| listing.borrow().live_roles.get(provider).cloned())
    {
        return roles;
    }
    let mut live = false;
    let roles = rt.block_on(async {
        tokio::time::timeout(Duration::from_millis(1500), discover(provider, &mut live))
            .await
            .unwrap_or_else(|_| offline(provider))
    });
    if live {
        let _ = EXEC_LISTING.try_with(|listing| {
            listing
                .borrow_mut()
                .live_roles
                .insert(provider.to_owned(), roles.clone());
        });
    }
    roles
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_version_in_each_family_wins_without_specialized_variants() {
        for (provider, ids, expected) in [
            (
                "openai-codex",
                &[
                    "gpt-6.9-sol",
                    "gpt-6.10-sol",
                    "gpt-6-luna",
                    "gpt-6.1-terra",
                    "gpt-6.3-astra",
                    "gpt-7-astra-healthcare",
                    "gpt-7-sol-preview",
                ][..],
                ["gpt-6.10-sol", "gpt-6.3-astra", "gpt-6-luna"],
            ),
            (
                "anthropic",
                &[
                    "claude-haiku-5-5",
                    "claude-sonnet-5",
                    "claude-sonnet-5-5",
                    "claude-opus-5-5",
                    "claude-opus-4-8-20251201",
                ],
                ["claude-sonnet-5-5", "claude-opus-5-5", "claude-haiku-5-5"],
            ),
            (
                "xai",
                &["grok-4.6", "grok-4.7", "grok-4.20-0309-reasoning"],
                ["grok-4.7"; 3],
            ),
            (
                "zai-coding-plan",
                &["glm-5.3-flash", "glm-5.4"],
                ["glm-5.4", "glm-5.4", "glm-5.3-flash"],
            ),
            (
                "google",
                &[
                    "gemini-3-flash",
                    "gemini-3-pro",
                    "gemini-3-flash-lite",
                    "gemini-4-pro-image",
                ],
                ["gemini-3-flash", "gemini-3-pro", "gemini-3-flash-lite"],
            ),
        ] {
            let models: Vec<_> = ids.iter().map(|id| host_model_info(provider, id)).collect();
            let roles = select(provider, &models, &ModelsDevProvider::default()).unwrap();
            assert_eq!([roles.main, roles.oracle, roles.child], expected);
        }
    }

    #[test]
    fn public_metadata_filters_and_breaks_ties_but_cannot_grant_access() {
        let mut catalog = ModelsDevProvider::default();
        for (id, price, tools) in [
            ("gpt-7-mini", 2, true),
            ("gpt-7-nano", 1, true),
            ("gpt-8-sol", 8, false),
            ("gpt-9-astra", 40, true),
        ] {
            let toml = format!(
                "[capabilities.tools]\nsupported = {tools}\n[cost.text.output]\nprice = {price}"
            );
            catalog.models.insert(
                id.into(),
                source_model_metadata(&toml.parse().unwrap()).unwrap(),
            );
        }
        let mut listed: Vec<_> = [
            "gpt-7-mini",
            "gpt-7-nano",
            "gpt-8-sol",
            "gpt-7-sol",
            "gpt-7-astra",
        ]
        .iter()
        .map(|id| host_model_info("openai", id))
        .collect();
        listed.last_mut().unwrap().supports_tools = false;
        let roles = select("openai", &listed, &catalog).unwrap();
        assert_eq!(roles.main, "gpt-7-sol");
        assert_eq!(roles.oracle, "gpt-7-sol");
        assert_eq!(roles.child, "gpt-7-nano");
        assert!(select("openai", &[], &catalog).is_none());
    }
}
