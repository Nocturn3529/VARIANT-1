use super::*;
use regex::Regex;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::LazyLock;

const BAD: &str = "Check the SearXNG endpoint, container name and local image settings.";
const DEFAULT_PORT: u16 = 8888;
const DEFAULT_IMAGE: &str = "docker.io/searxng/searxng:latest";

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Config {
    pub selected: bool,
    pub managed: bool,
    pub autostart: bool,
    pub url: Url,
    pub host: String,
    pub port: u16,
    pub name: String,
    pub image: String,
    pub local: Option<SocketAddr>,
}

fn text<'a>(block: &'a Value, key: &str, default: &'a str) -> Result<&'a str> {
    match block.get(key) {
        Some(Value::String(value))
            if value.len() <= 2048 && !value.chars().any(char::is_control) =>
        {
            Ok(if value.trim().is_empty() {
                default
            } else {
                value.trim()
            })
        }
        None | Some(Value::Null) => Ok(default),
        _ => bail!(BAD),
    }
}

fn flag(block: &Value, key: &str, default: bool) -> Result<bool> {
    block
        .get(key)
        .map_or(Ok(default), |v| v.as_bool().context(BAD))
}

fn local_ip(host: &str) -> Option<IpAddr> {
    match host {
        "127.0.0.1" | "localhost" => Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        "::1" | "[::1]" => Some(IpAddr::V6(Ipv6Addr::LOCALHOST)),
        _ => None,
    }
}

pub(super) fn full_id(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
}

fn image_name(value: &str) -> bool {
    static IMAGE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:[a-z0-9]+(?:[.-][a-z0-9]+)*(?::[0-9]{1,5})?/)?(?:[a-z0-9]+(?:[._-][a-z0-9]+)*/)*[a-z0-9]+(?:[._-][a-z0-9]+)*(?::[A-Za-z0-9_][A-Za-z0-9_.-]{0,127})?(?:@sha256:[0-9a-f]{64})?$"
    ).unwrap()
    });
    value.len() <= 384
        && value
            .strip_prefix("sha256:")
            .map_or_else(|| IMAGE.is_match(value), full_id)
}

impl Config {
    pub fn parse(web: &Value) -> Result<Self> {
        let block = &web["searxng"];
        ensure!(
            (web.is_object() || web.is_null()) && (block.is_object() || block.is_null()),
            BAD
        );
        let selected = flag(web, "enabled", true)?
            && text(web, "provider", "")?.eq_ignore_ascii_case("searxng");
        let managed = flag(block, "managed", false)?;
        let autostart = flag(block, "autostart", false)?;
        let name = text(block, "container_name", "variant1-searxng")?;
        ensure!(
            name.len() <= 128
                && name.as_bytes()[0].is_ascii_alphanumeric()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)),
            BAD
        );
        let image = text(block, "docker_image", DEFAULT_IMAGE)?;
        ensure!(image_name(image), BAD);
        let raw = text(block, "base_url", "")?;
        let fallback;
        let raw = if raw.is_empty() {
            let ip = local_ip(text(block, "host", "127.0.0.1")?).context(BAD)?;
            fallback = format!("http://{}", SocketAddr::new(ip, DEFAULT_PORT));
            &fallback
        } else {
            raw
        };
        let mut url = super::super::http::valid_url(raw).context(BAD)?;
        ensure!(url.query().is_none() && url.fragment().is_none(), BAD);
        let host = url.host_str().context(BAD)?.to_owned();
        let ip = local_ip(&host);
        let mut local = None;
        if let Some(ip) = ip.filter(|_| url.scheme() == "http" && url.path() == "/") {
            let authority = raw.split_once("://").context(BAD)?.1;
            let raw_authority = authority.strip_suffix('/').unwrap_or(authority);
            ensure!(!raw_authority.contains('/'), BAD);
            let raw_host = raw_authority
                .strip_prefix('[')
                .and_then(|v| v.split_once(']').map(|p| p.0))
                .unwrap_or_else(|| raw_authority.split(':').next().unwrap_or_default());
            ensure!(local_ip(&raw_host.to_ascii_lowercase()) == Some(ip), BAD);
            let saved = match block.get("port") {
                None | Some(Value::Null) => None,
                Some(value) => Some(
                    value
                        .as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .or_else(|| value.as_str()?.parse().ok())
                        .filter(|n| *n > 0)
                        .context(BAD)?,
                ),
            };
            let explicit = url.port_or_known_default().context(BAD)?;
            let port = match (explicit, saved) {
                (DEFAULT_PORT, Some(saved)) => saved,
                (other, Some(saved))
                    if other != saved && saved != DEFAULT_PORT && url.port().is_some() =>
                {
                    bail!(BAD)
                }
                (_, Some(saved)) if url.port().is_none() => saved,
                (port, _) => port,
            };
            ensure!(port > 0, BAD);
            let endpoint = SocketAddr::new(ip, port);
            url = Url::parse(&format!("http://{endpoint}")).map_err(|_| anyhow::anyhow!(BAD))?;
            local = Some(endpoint);
        }
        let host = url
            .host_str()
            .context(BAD)?
            .trim_matches(['[', ']'])
            .to_owned();
        let port = url
            .port_or_known_default()
            .filter(|n| *n > 0)
            .context(BAD)?;
        Ok(Self {
            selected,
            managed,
            autostart,
            url,
            host,
            port,
            name: name.to_owned(),
            image: image.to_owned(),
            local,
        })
    }

    pub fn same_target(&self, other: &Self) -> bool {
        self.managed == other.managed
            && self.url == other.url
            && self.name == other.name
            && self.image == other.image
    }

    pub fn base(&self) -> String {
        self.url.as_str().trim_end_matches('/').to_owned()
    }
}
