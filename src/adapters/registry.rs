//! Python module: `adapters/registry.py`.
//!
//! Which adapter serves which provider.

use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::adapters::allowances::{
    self, Allowances, Unreadable, check_claude_with_timeout, ask_antigravity_with_timeout,
    ask_codex_with_timeout,
};
use crate::adapters::base::Adapter;
use crate::adapters::formats::Allowance;
use crate::adapters::opencode::OpenCodeAdapter;
use crate::adapters::written::{
    supported, RefreshFuture, WrittenAdapter, WrittenOptions,
};
use crate::config::{ConfigError, OrderedMap, ProviderConfig, Settings};
use crate::db::Database;
use crate::models::{Outcome, TurnResult, Usage};
use crate::orchestrator::limiter::SpeedLimiter;
use crate::orchestrator::providers::Providers;
use crate::security::broker::{Broker, BrokerOptions, Gate, OnAnswer};
use crate::security::supplies::Supplies;

/// What the registry needs from the office. The orchestrated office implements this once it is ported.
pub trait Office {
    fn settings(&self) -> Rc<Settings>;
    fn db(&self) -> Rc<Database>;
    fn supplies(&self) -> Rc<Supplies>;
    fn providers(&self) -> Rc<Providers>;
    fn inference_gate(&self, provider: &str) -> Gate;
    fn record_answer(&self, provider: &str) -> OnAnswer;

    /// The time allowances asks a program, normally `allowances::TIMEOUT`.
    fn allowance_timeout(&self) -> f64 {
        allowances::TIMEOUT
    }
}

fn has_adapter(kind: &str) -> bool {
    kind == "opencode" || supported(kind).is_some()
}

fn missing_adapter(name: &str, kind: &str) -> String {
    format!("provider {name}: there is no adapter for kind '{kind}' yet; set enabled = false")
}

pub fn check_kinds(settings: &Settings) -> Result<(), ConfigError> {
    for (name, provider) in settings.providers.iter() {
        if provider.enabled && provider.kind != "mock" && !has_adapter(&provider.kind) {
            return Err(ConfigError(missing_adapter(name, &provider.kind)));
        }
    }
    Ok(())
}

pub fn default_adapters<O: Office>(office: &O) -> OrderedMap<Rc<dyn Adapter>> {
    let mut found: OrderedMap<Rc<dyn Adapter>> = OrderedMap::new();
    let settings = office.settings();
    for (name, provider) in settings.providers.iter() {
        if !provider.enabled {
            continue;
        }
        if has_adapter(&provider.kind) {
            if provider.kind == "opencode" {
                let adapter = OpenCodeAdapter::new(
                    Rc::clone(&settings),
                    provider.clone(),
                    broker_factory(office, name, provider),
                    office.supplies(),
                );
                found.insert(name.clone(), Rc::new(adapter));
            } else {
                let adapter = written(office, name, provider);
                found.insert(name.clone(), Rc::new(adapter));
            }
        } else if provider.kind != "mock" {
            log::error!("{}", missing_adapter(name, &provider.kind));
        }
    }
    found
}

fn turn_result(outcome: Outcome, detail: String) -> TurnResult {
    TurnResult {
        outcome,
        text: String::new(),
        structured: None,
        session_id: None,
        usage: Usage::default(),
        detail,
        retry_at: None,
    }
}

fn written<O: Office>(office: &O, name: &str, provider: &ProviderConfig) -> WrittenAdapter {
    let program = supported(&provider.kind).expect("supported provider kind");
    let known = Allowances::new(office.db());
    let settings = office.settings();

    let ours_known = known.clone();
    let ours_name = name.to_string();
    let ours_kind = provider.kind.clone();
    let ours: Rc<dyn Fn() -> Vec<Allowance>> = Rc::new(move || {
        // Antigravity has others as well, for models that the office does not use there.
        let everything = ours_known
            .known(&ours_name)
            .expect("read allowances from the database");
        if ours_kind == "antigravity" {
            everything
                .into_iter()
                .filter(|allowance| allowance.name.starts_with("gemini"))
                .collect()
        } else {
            everything
        }
    });

    let refresh_known = known.clone();
    let refresh_ours = Rc::clone(&ours);
    let refresh_name = name.to_string();
    let refresh_kind = provider.kind.clone();
    let refresh_settings = Rc::clone(&settings);
    let timeout = office.allowance_timeout();
    let refresh: Rc<dyn Fn() -> RefreshFuture> = Rc::new(move || {
        let settings = Rc::clone(&refresh_settings);
        let kind = refresh_kind.clone();
        let name = refresh_name.clone();
        let known = refresh_known.clone();
        let ours = Rc::clone(&refresh_ours);
        Box::pin(async move {
            let result: Result<Option<TurnResult>, Unreadable> = async {
                if kind == "claude" {
                    // it says how much is left only in answers
                    check_claude_with_timeout(&settings, timeout).await?;
                    return Ok(None);
                }
                if kind == "antigravity" {
                    let found = ask_antigravity_with_timeout(&settings, timeout).await?;
                    known
                        .save(&name, &found, true)
                        .expect("save allowances in the database");
                    if ours().is_empty() {
                        return Err(Unreadable(
                            "agy did not say how much is left for Gemini".to_string(),
                        ));
                    }
                    return Ok(None);
                }
                let (allowances, possible) =
                    ask_codex_with_timeout(&settings, timeout).await?;
                known
                    .save(&name, &allowances, true)
                    .expect("save allowances in the database");
                Ok(if possible {
                    None
                } else {
                    Some(turn_result(
                        Outcome::Quota,
                        "the usage of the plan is used up".to_string(),
                    ))
                })
            }
            .await;
            match result {
                Ok(done) => done,
                Err(error) => Some(turn_result(Outcome::Unavailable, error.to_string())),
            }
        })
    });

    let save_known = known.clone();
    let save_name = name.to_string();
    let save: Rc<dyn Fn(&[Allowance])> = Rc::new(move |found| {
        save_known
            .save(&save_name, found, false)
            .expect("save allowances in the database");
    });

    let providers = office.providers();
    let distrust_name = name.to_string();
    let distrust: Rc<dyn Fn(&str)> = Rc::new(move |reason| {
        providers
            .pause(&distrust_name, true, Some(reason))
            .expect("pause provider in the database");
    });

    WrittenAdapter::new(
        settings,
        provider.clone(),
        program,
        WrittenOptions {
            allowances: ours,
            refresh: Some(refresh),
            save,
            distrust,
        },
    )
}

fn home_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
        return Some(PathBuf::from(home));
    }
    nix::unistd::User::from_uid(nix::unistd::getuid())
        .ok()
        .flatten()
        .map(|user| user.dir)
}

fn expanduser(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if text == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    } else if let Some(rest) = text.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    } else if let Some(rest) = text.strip_prefix('~') {
        let (name, tail) = match rest.split_once('/') {
            Some((name, tail)) => (name, Some(tail)),
            None => (rest, None),
        };
        if !name.is_empty() {
            if let Ok(Some(user)) = nix::unistd::User::from_name(name) {
                return match tail {
                    Some(tail) => user.dir.join(tail),
                    None => user.dir,
                };
            }
        }
    }
    path.to_path_buf()
}

fn broker_factory<O: Office>(
    office: &O,
    name: &str,
    provider: &ProviderConfig,
) -> Rc<dyn Fn() -> Rc<Broker>> {
    let name = name.to_string();
    let provider = provider.clone();
    let requests = office.settings().concurrency.requests;
    let gate = office.inference_gate(&name);
    let on_answer = office.record_answer(&name);
    Rc::new(move || {
        let missing = provider
            .base_url
            .as_deref()
            .is_none_or(str::is_empty)
            || provider
                .api_key_file
                .as_deref()
                .is_none_or(str::is_empty);
        if missing {
            panic!(
                "{}",
                ConfigError(format!(
                    "provider {name} needs base_url and api_key_file"
                ))
            );
        }
        let base_url = provider.base_url.as_deref().expect("checked base_url");
        let api_key_file = provider
            .api_key_file
            .as_deref()
            .expect("checked api_key_file");
        let limiter = Rc::new(SpeedLimiter::new(requests));
        let key = fs::read_to_string(expanduser(Path::new(api_key_file)))
            .expect("read API key file")
            .trim()
            .to_string();
        Rc::new(Broker::new(
            base_url,
            &key,
            limiter,
            BrokerOptions {
                gate: Rc::clone(&gate),
                on_answer: Rc::clone(&on_answer),
                ..Default::default()
            },
        ))
    })
}
