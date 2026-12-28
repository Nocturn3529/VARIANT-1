use super::*;
use std::time::{Duration, Instant};
use variant1_runtime::web_search::managed::startup_options;

const GET: &str = "web_search:choices:get";
const SELECT: &str = "web_search:choices:select";
const TTL: Duration = Duration::from_secs(120);
const SUPPORTED: [&str; 11] = [
    "disabled",
    "variant1",
    "ddgs",
    "searxng",
    "brave-free",
    "exa",
    "firecrawl",
    "keenable",
    "parallel",
    "tavily",
    "xai",
];

pub(in crate::native) struct ChoiceReview {
    request: String,
    id: String,
    expires: Instant,
    stamp: Stamp,
    active: String,
    choices: Vec<Value>,
}

impl ChoiceReview {
    // This changes only SearXNG preferences. In particular it must not select
    // SearXNG or discard an existing anonymous/keyed provider agreement.
    pub(super) fn configure(&self, config: &mut Value, edit: &Value) -> Result<()> {
        let row = self
            .choices
            .iter()
            .find(|r| r["provider"] == "searxng")
            .context(FAILED)?;
        ensure!(
            row["access"] == "anonymous" && !SearchConfig::read(config)?.isolated,
            FAILED
        );
        ensure!(edit.as_object().is_some_and(|v| v.len() == 2), FAILED);
        let base = edit["base_url"].as_str().context(FAILED)?;
        let auto = edit["autostart"].as_bool().context(FAILED)?;
        let url = reqwest::Url::parse(base)?;
        ensure!(
            config::url(&edit["base_url"])? == base && url.port() != Some(0),
            FAILED
        );
        let local = url.scheme() == "http"
            && url.path() == "/"
            && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"));
        ensure!(!auto || local && row["managed"] == true, FAILED);
        if config.is_null() {
            *config = json!({});
        }
        ensure!(
            config.is_object() && (config["searxng"].is_null() || config["searxng"].is_object()),
            FAILED
        );
        config["searxng"]["base_url"] = base.into();
        config["searxng"]["autostart"] = auto.into();
        if local {
            config["searxng"]["port"] = url.port_or_known_default().context(FAILED)?.into();
        }
        let checked = SearchConfig::checked(config.clone())?;
        ensure!(checked.active["searxng"]["base_url"] == base, FAILED);
        if self.active == "searxng" {
            config["native_choice"] = checked.entry("searxng", false)?;
        }
        ensure!(!SearchConfig::read(config)?.isolated, FAILED);
        Ok(())
    }

    pub(super) fn select(&self, config: &mut Value, provider: &str) -> Result<()> {
        let row = self
            .choices
            .iter()
            .find(|row| row["provider"] == provider)
            .context(FAILED)?;
        ensure!(
            provider != self.active && row["access"] != "unavailable",
            FAILED
        );
        config::select(config, provider)?;
        if matches!(provider, "searxng" | "tavily" | "firecrawl") {
            let active = SearchConfig::read(config)?.active;
            let url = active[provider]["base_url"]
                .as_str()
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .or_else(|| row["origins"][0].as_str())
                .context(FAILED)?;
            config[provider]["base_url"] = url.into();
        }
        if provider == "searxng" || credentials::destination(provider).is_some() {
            config["native_choice"] = row.clone();
        }
        Ok(())
    }

    pub(super) fn valid(&self, stamp: Stamp) -> bool {
        self.stamp == stamp && Instant::now() < self.expires
    }

    pub(super) fn accepts(&self, stamp: Stamp, choice: &Value) -> bool {
        self.valid(stamp)
            && choice["provider"] != self.active
            && choice["access"] != "unavailable"
            && self.choices.contains(choice)
    }
}

impl SearchConfig {
    fn entry(&self, provider: &str, saved: bool) -> Result<Value> {
        ensure!(saved || !matches!(provider, "xai" | "brave-free"), BAD_KEY);
        let origins = WebSearch::review_origins(&self.active, saved)?;
        ensure!(origins.iter().all(|origin| origin.len() <= 512), FAILED);
        let (managed, autostart) = if provider == "searxng" {
            startup_options(&self.managed)?
        } else {
            (false, false)
        };
        let access = match provider {
            "disabled" => "disabled",
            _ if saved => "saved",
            _ => "anonymous",
        };
        Ok(
            json!({"provider":provider,"access":access,"origins":origins,
            "managed":managed,"autostart":autostart}),
        )
    }

    pub(super) fn validate_choice(&self) -> Result<()> {
        let config = &self.active;
        let provider = config["provider"].as_str().context(FAILED)?;
        let choice = &config["native_choice"];
        let saved = choice["access"] == "saved";
        ensure!(config["enabled"] != false, FAILED);
        if provider == "searxng" {
            ensure!(!saved, FAILED);
        } else {
            let base = credentials::destination(provider).context(FAILED)?;
            if saved {
                ensure!(
                    config[provider].get("base_url").is_none_or(|v| {
                        v.as_str().is_some_and(|s| s.trim_end_matches('/') == base)
                    }),
                    FAILED
                );
            }
        }
        ensure!(*choice == self.entry(provider, saved)?, FAILED);
        Ok(())
    }
}

pub(super) fn lookup<T>(
    settings: &Value,
    config: &Value,
    key: Option<&Path>,
    provider: &str,
    read: impl FnOnce(&str) -> T,
) -> Result<Option<T>> {
    let reviewed = config
        .get("native_choice")
        .filter(|_| config["provider"] == provider);
    if reviewed.is_some_and(|row| row["access"] == "anonymous") {
        return Ok(None);
    }
    let found = credentials::lookup(settings, config, key, provider, read)?;
    ensure!(reviewed.is_none() || found.is_some(), BAD_KEY);
    Ok(found)
}

impl Web {
    pub(super) fn choice(&self, settings: &Value, config: &Value, provider: &str) -> Result<Value> {
        let mut next = config.clone();
        config::select(&mut next, provider)?;
        let search = SearchConfig::read(&next)?;
        let saved = credentials::destination(provider).is_some()
            && lookup(
                settings,
                config,
                self.reader.key.as_deref(),
                provider,
                |_| (),
            )?
            .is_some();
        search.entry(provider, saved)
    }

    fn choices(&self, request: String) -> Result<ChoiceReview> {
        let stamp = self.stamp.lock().ok().context(FAILED)?;
        let active = field(&self.passive_status(), "provider").to_owned();
        ensure!(SUPPORTED.contains(&active.as_str()), FAILED);
        let choices = self.reader.inspect(*stamp, |settings, config| {
            Ok(SUPPORTED
                .iter()
                .map(|name| {
                    self.choice(settings, config, name).unwrap_or_else(|_| {
                        json!({
                            "provider":name, "access":"unavailable","origins":[],
                            "managed":false,"autostart":false
                        })
                    })
                })
                .collect())
        })?;
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!(FAILED))?;
        Ok(ChoiceReview {
            request,
            id: bytes.iter().map(|byte| format!("{byte:02x}")).collect(),
            expires: Instant::now() + TTL,
            stamp: *stamp,
            active,
            choices,
        })
    }
}

impl Native {
    async fn handle_choice(&self, peer: &mut Peer, msg: &Value, request: &str) -> Result<Value> {
        let previous = peer.search_review.take();
        ensure!(peer.pinned.is_none() && !request.is_empty(), FAILED);
        let service = self.integrations.search.clone();
        let fields = msg.as_object().context(FAILED)?;
        if msg["type"] == GET {
            ensure!(fields.len() == 2, FAILED);
            let id = request.to_owned();
            let (review, status) = tokio::task::spawn_blocking(move || {
                let review = service.choices(id)?;
                let status = service.managed.public_status();
                Ok::<_, anyhow::Error>((review, status))
            })
            .await??;
            let mut result = json!({"provider":review.active,"review_id":review.id,
                "expires_in_ms":TTL.as_millis(),"choices":review.choices});
            if !self.trial
                && config::url(&status["base_url"]).is_ok()
                && review
                    .choices
                    .iter()
                    .any(|r| r["provider"] == "searxng" && r["access"] == "anonymous")
            {
                result["searxng_config"] =
                    json!({"base_url":status["base_url"], "autostart":status["autostart"]});
                result["searxng_running"] = status["running"].clone();
            }
            peer.search_review = Some(review);
            return Ok(result);
        }
        let review = previous.context(FAILED)?;
        let provider = msg["provider"].as_str().context(FAILED)?;
        let edit = msg.get("searxng");
        ensure!(
            fields.len() == 5 + usize::from(edit.is_some())
                && msg["type"] == SELECT
                && msg["confirmed"] == true
                && request != review.request
                && msg["review_id"] == review.id
                && (provider == review.active) == edit.is_some()
                && (edit.is_none() || !self.trial)
                && SUPPORTED.contains(&provider),
            FAILED
        );
        let mut result = json!({"provider":provider,"review_id":review.id});
        let mut settings = json!({"provider":provider});
        if let Some(edit) = edit {
            settings["searxng"] = edit.clone();
            result["searxng"] = edit.clone();
        }
        let change = Update::Settings(settings, Some(review));
        let socket = peer.out.clone();
        let stop = self.stopping.clone();
        tokio::task::spawn_blocking(move || {
            service.apply_guarded(change, |_, _, _| {
                ensure!(!socket.is_closed() && !*stop.borrow(), FAILED);
                Ok(())
            })
        })
        .await??;
        Ok(result)
    }

    pub(in crate::native) async fn search_choices(
        &self,
        peer: &mut Peer,
        msg: &Value,
    ) -> Result<()> {
        let read = msg["type"] == GET;
        let request = msg["request_id"]
            .as_str()
            .filter(|id| (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic()))
            .unwrap_or_default();
        let result = self.handle_choice(peer, msg, request).await;
        let ok = result.is_ok();
        let mut reply = result.unwrap_or_else(|_| json!({"error":"search_review_unavailable"}));
        reply["ok"] = ok.into();
        reply["schema"] = "variant1.search-choices.v1".into();
        reply["type"] = "web_search:choices".into();
        reply["operation"] = if read { "get" } else { "select" }.into();
        reply["request_id"] = request.into();
        let sent = send(&peer.out, reply).await;
        if ok && !read {
            let service = self.integrations.search.clone();
            let current = tokio::task::spawn_blocking(move || service.public_status()).await?;
            self.notify(
                "",
                json!({"type":"tools","web_search":current}),
                Some(&peer.id),
            );
        }
        sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_an_inactive_server_persists_and_invalidates_an_older_review() -> Result<()> {
        use std::fs;
        let profile = tempfile::tempdir()?;
        let root = profile.path().canonicalize()?;
        fs::create_dir(root.join("config"))?;
        fs::write(root.join("config/llm_config.json"), br#"{"mode":"local"}"#)?;
        let path = root.join("config/tools.json");
        fs::write(
            &path,
            br#"{"web_search":{"provider":"disabled","searxng":{"managed":true}}}"#,
        )?;
        let catalog = Catalog::open_from(&root, &root, None)?;
        let web = Web::open(&root, &catalog, None)?;
        let older = web.choices("earlier".into())?;
        let fresh = web.choices("newer".into())?;
        let change = json!({"provider":"disabled","searxng":{"base_url":"http://127.0.0.1:8819","autostart":true}});
        web.apply(Update::Settings(change.clone(), Some(fresh)))?;
        let written = fs::read(&path)?;
        let saved: Value = serde_json::from_slice(&written)?;
        assert_eq!(saved["web_search"]["provider"], "disabled");
        assert_eq!(
            saved["web_search"]["searxng"]["base_url"],
            change["searxng"]["base_url"]
        );
        assert_eq!(saved["web_search"]["searxng"]["autostart"], true);
        assert!(!startup_options(&saved["web_search"])?.1);
        assert!(web.apply(Update::Settings(change, Some(older))).is_err());
        assert_eq!(fs::read(&path)?, written);
        Ok(())
    }

    #[test]
    fn endpoint_changes_preserve_route_and_refresh_only_its_own_agreement() -> Result<()> {
        let mut review = ChoiceReview {
            request: "get".into(),
            id: "proof".into(),
            expires: Instant::now() + TTL,
            stamp: Stamp {
                tools: [0; 32],
                credentials: [0; 32],
                generation: 0,
            },
            active: "searxng".into(),
            choices: vec![json!({"provider":"searxng","access":"anonymous","managed":true})],
        };
        let mut config =
            json!({"provider":"searxng","searxng":{"managed":true,"port":8888,"language":"en"}});
        config["native_choice"] = SearchConfig::checked(config.clone())?.entry("searxng", false)?;
        let proposal = json!({"base_url":"http://127.0.0.1:8222","autostart":true});
        review.configure(&mut config, &proposal)?;
        assert_eq!(config["searxng"]["language"], "en");
        assert_eq!(config["searxng"]["port"], 8222);
        assert_eq!(config["native_choice"]["autostart"], true);
        assert_eq!(config["native_choice"]["origins"][0], proposal["base_url"]);
        assert!(!SearchConfig::read(&config)?.isolated);
        for invalid in [
            json!({"base_url":"https://user:pw@example.invalid","autostart":false}),
            json!({"base_url":"https://example.invalid","autostart":true}),
            json!({"base_url":"http://127.0.0.1:8888","autostart":true,"managed":true}),
            json!({"base_url":"https://example.invalid?x","autostart":false}),
        ] {
            assert!(review.configure(&mut config.clone(), &invalid).is_err());
        }
        review.active = "disabled".into();
        config::select(&mut config, "disabled")?;
        review.configure(
            &mut config,
            &json!({"base_url":"https://example.invalid/search","autostart":false}),
        )?;
        assert_eq!(config["provider"], "disabled");
        assert!(config.get("native_choice").is_none());
        review.choices[0]["managed"] = false.into();
        assert!(review.configure(&mut config, &proposal).is_err());
        Ok(())
    }

    #[test]
    fn a_saved_origin_and_autostart_agreement_must_still_match_on_reopen() -> Result<()> {
        let mut config = json!({"provider":"searxng","searxng":{"base_url":"http://127.0.0.1:8888",
            "managed":true,"port":8282,"autostart":false}});
        config["native_choice"] = SearchConfig::read(&config)?.entry("searxng", false)?;
        let search = SearchConfig::read(&config)?;
        assert!(!search.isolated);
        assert_eq!(search.active["provider"], "searxng");
        for (name, value) in [
            ("port", json!(8283)),
            ("managed", json!(false)),
            ("autostart", json!(true)),
            ("base_url", json!("file:///private")),
        ] {
            let mut changed = config.clone();
            changed["searxng"][name] = value;
            let blocked = SearchConfig::read(&changed)?;
            assert!(blocked.isolated);
            assert_eq!(blocked.active["provider"], "disabled");
            assert!(!startup_options(&blocked.managed)?.1);
        }
        Ok(())
    }

    #[test]
    fn a_review_cannot_turn_an_anonymous_search_into_a_keyed_request_or_the_reverse() -> Result<()>
    {
        let mut config = json!({"provider":"exa"});
        let anonymous = SearchConfig::read(&config)?.entry("exa", false)?;
        let saved = SearchConfig::read(&config)?.entry("exa", true)?;
        assert_ne!(anonymous["origins"], saved["origins"]);
        config["native_choice"] = anonymous;
        let settings = json!({"cloud":{"keys":{"service-web-exa":"inaccessible"}}});
        assert_eq!(lookup(&settings, &config, None, "exa", |_| ())?, None);
        config["native_choice"] = saved;
        assert!(lookup(&Value::Null, &config, None, "exa", |_| ()).is_err());
        config["native_choice"]["access"] = "anonymous".into();
        assert_eq!(SearchConfig::read(&config)?.active["provider"], "disabled");
        Ok(())
    }

    #[test]
    fn apply_rechecks_the_exact_access_mode_and_expiry() {
        let stamp = Stamp {
            tools: [1; 32],
            credentials: [2; 32],
            generation: 3,
        };
        let mut choice = json!({"provider":"exa","access":"anonymous",
            "origins":["https://mcp.exa.ai"],"managed":false,"autostart":false});
        let mut review = ChoiceReview {
            id: "id".into(),
            request: "get".into(),
            active: "disabled".into(),
            stamp,
            choices: vec![choice.clone()],
            expires: Instant::now() + TTL,
        };
        assert!(review.accepts(stamp, &choice));
        assert!(!review.accepts(
            Stamp {
                generation: 4,
                ..stamp
            },
            &choice
        ));
        choice["access"] = "saved".into();
        assert!(!review.accepts(stamp, &choice));
        choice["access"] = "anonymous".into();
        review.expires = Instant::now();
        assert!(!review.accepts(stamp, &choice));
    }
}
