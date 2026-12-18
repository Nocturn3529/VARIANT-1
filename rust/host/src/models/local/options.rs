use super::library::{Selection, Stamp};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub(super) struct Options {
    pub address: SocketAddr,
    pub binary: PathBuf,
    pub managed: bool,
    pub budget: i64,
    pub context: i64,
    pub floor: i64,
    pub(super) backend: String,
    device: String,
    gpu: Option<i64>,
    threads: i64,
    flash: String,
    cache: [String; 2],
    prompt: bool,
    metrics: bool,
    parallel: i64,
    ubatch: i64,
    cache_reuse: i64,
    cache_ram: i64,
    checkpoints: i64,
    sleep_idle: i64,
    fit_target: i64,
    extras: Vec<String>,
}

fn text(data: &Value, key: &str, default: &str) -> Result<String> {
    let value = match data.get(key) {
        Some(v) => v.as_str().context("invalid local option")?.trim(),
        None => default,
    };
    ensure!(
        value.len() <= 4096 && !value.chars().any(char::is_control),
        "invalid local option"
    );
    Ok(value.to_owned())
}

fn number(data: &Value, key: &str, default: i64) -> Result<i64> {
    let Some(value) = data.get(key) else {
        return Ok(default);
    };
    let n = value
        .as_i64()
        .or_else(|| value.as_str()?.parse().ok())
        .context("invalid local option")?;
    ensure!(i32::try_from(n).is_ok(), "local option too large");
    Ok(n)
}

fn flag(data: &Value, key: &str, default: bool) -> Result<bool> {
    match data.get(key) {
        Some(v) => v.as_bool().context("invalid local option"),
        None => Ok(default),
    }
}

fn extras(data: &Value) -> Result<Vec<String>> {
    let mut result = Vec::new();
    let Some(value) = data.get("extra_args") else {
        return Ok(result);
    };
    let input = value
        .as_array()
        .filter(|v| v.len() <= 48)
        .context("invalid llama arguments")?;
    let mut iter = input.iter();
    while let Some(item) = iter.next() {
        let name = item.as_str().context("invalid llama argument")?;
        result.push(name.to_owned());
        match name {
            "--no-mmap" | "--mmap" | "--mlock" | "--no-warmup" | "--no-webui" | "--jinja"
            | "--no-jinja" | "--no-kv-offload" | "--no-op-offload" => (),
            "--batch-size" | "-b" | "--threads-batch" | "-tb" | "--threads" | "-t" => {
                let n = iter
                    .next()
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|n| *n > 0)
                    .context("invalid llama count")?;
                result.push(n.to_string());
            }
            _ => bail!("unsupported local llama argument"),
        }
    }
    Ok(result)
}

impl Options {
    pub fn parse(settings: &Value, app_root: &Path) -> Result<Self> {
        let runtime = text(&settings["inference"], "runtime", "llamacpp")?;
        ensure!(
            runtime.eq_ignore_ascii_case("llamacpp"),
            "another local runtime configured"
        );
        let cfg = &settings["local"];
        ensure!(cfg.is_null() || cfg.is_object(), "invalid local runtime");
        let ip: IpAddr = text(cfg, "host", "127.0.0.1")?
            .parse()
            .context("invalid local host")?;
        ensure!(ip.is_loopback(), "only loopback llama.cpp is supported");
        let port = number(cfg, "port", 8080)?.try_into()?;
        let managed = flag(cfg, "autostart", true)?;
        ensure!(managed || port != 0, "missing external port");
        let pin = text(cfg, "binary", "")?;
        let relative = pin.replace('\\', "/");
        let binary = match relative
            .strip_prefix("./")
            .unwrap_or(&relative)
            .to_ascii_lowercase()
            .as_str()
        {
            "" | "bin/llama-server" | "bin/llama-server.exe" => {
                app_root.join("bin").join(if cfg!(windows) {
                    "llama-server.exe"
                } else {
                    "llama-server"
                })
            }
            _ if Path::new(&pin).is_absolute() => PathBuf::from(pin),
            _ => app_root.join(relative),
        };
        ensure!(
            binary.is_absolute()
                && !binary
                    .components()
                    .any(|c| c == std::path::Component::ParentDir),
            "invalid local binary"
        );
        let automatic = |key: &str| {
            cfg[key]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("auto"))
        };
        let context = if automatic("ctx_size") || cfg["ctx_size"] == 0 {
            0
        } else {
            number(cfg, "ctx_size", 8192)?.max(2048)
        };
        let gpu = if automatic("n_gpu_layers") || cfg.get("n_gpu_layers").is_none() {
            None
        } else {
            Some(number(cfg, "n_gpu_layers", 0)?)
        };
        let flash = match cfg["flash_attn"].as_bool() {
            Some(true) => "on".to_owned(),
            Some(false) => "off".to_owned(),
            None => text(cfg, "flash_attn", "auto")?.to_lowercase(),
        };
        ensure!(
            matches!(flash.as_str(), "on" | "off" | "auto"),
            "invalid flash attention setting"
        );
        let device = text(cfg, "device", "")?;
        let cache = [
            text(cfg, "cache_type_k", "q8_0")?,
            text(cfg, "cache_type_v", "q8_0")?,
        ];
        ensure!(
            cache.iter().chain([&device]).all(|v| !v.starts_with('-')),
            "invalid device or cache setting"
        );
        Ok(Self {
            address: SocketAddr::new(ip, port),
            binary,
            managed,
            context,
            gpu,
            flash,
            device,
            cache,
            floor: number(cfg, "fit_min_ctx", 4096)?.max(2048),
            budget: number(cfg, "reasoning_budget", 0)?,
            backend: text(cfg, "backend", "auto")?.to_lowercase(),
            threads: number(cfg, "threads", 0)?,
            prompt: flag(cfg, "cache_prompt", true)?,
            metrics: flag(cfg, "metrics", true)?,
            parallel: number(cfg, "parallel", 1)?.max(1),
            extras: extras(cfg)?,
            ubatch: number(cfg, "ubatch", 0)?,
            cache_reuse: number(cfg, "cache_reuse", 256)?.max(0),
            cache_ram: number(cfg, "cache_ram_mb", 512)?.max(0),
            checkpoints: number(cfg, "ctx_checkpoints", 8)?.max(0),
            sleep_idle: number(cfg, "sleep_idle_seconds", 1800)?.max(0),
            fit_target: number(cfg, "fit_target_mb", 1024)?.max(0),
        })
    }

    pub fn executable(&self) -> Result<Stamp> {
        let stamp = Stamp::file(&self.binary)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                self.binary.metadata()?.permissions().mode() & 0o111 != 0,
                "llama binary is not executable"
            );
        }
        Ok(stamp)
    }

    pub fn status(&self) -> Value {
        let context = if self.context == 0 {
            json!("auto")
        } else {
            json!(self.context)
        };
        json!({
            "runtime_id":"llamacpp","display_name":"llama.cpp","managed":self.managed,"backend":self.backend,"device":self.device,
            "context":context,"effective_context":if self.context==0{8192}else{self.context},
            "effective_context_source":if self.context==0{"unverified_auto_default"}else{"configured"},
            "gpu_layers":self.gpu.map_or(json!("auto"),Value::from),"parallel_slots":1,
            "requested_parallel_slots":self.parallel,"flash_attn":self.flash,"cache_prompt":self.prompt,
            "cache_reuse":self.cache_reuse,"cache_ram_mb":self.cache_ram,"sleep_idle_seconds":self.sleep_idle,
            "metrics":self.metrics,"runtime_flags_probed":false,"degraded_options":[],"effective_launch":{},
            "ready":false,"pid":null,"supports_reasoning":true,
        })
    }

    pub fn launch(
        &self,
        selection: &Selection,
        addr: SocketAddr,
        alias: &str,
        supported: &HashSet<String>,
    ) -> Result<(Vec<String>, Value)> {
        let mut args = vec![
            self.binary
                .to_str()
                .context("invalid binary path")?
                .to_owned(),
            "-m".into(),
            selection.path.clone(),
            "--host".into(),
            addr.ip().to_string(),
            "--port".into(),
            addr.port().to_string(),
        ];
        let alias_key = if supported.contains("--alias") {
            "--alias"
        } else {
            "-a"
        };
        ensure!(
            supported.contains("--host")
                && supported.contains("--port")
                && supported.contains(alias_key),
            "llama-server cannot confirm endpoint identity"
        );
        args.extend([alias_key.to_owned(), alias.to_owned()]);
        let mut status = self.status();
        let mut omitted = Vec::new();
        if self.parallel != 1 {
            omitted.push("parallel_clamped_to_scheduler_capacity")
        }
        if self.backend == "cpu" || self.gpu.is_some() {
            args.extend([
                "-ngl".into(),
                if self.backend == "cpu" {
                    "0".into()
                } else {
                    self.gpu.unwrap_or_default().to_string()
                },
            ])
        }
        if self.context > 0 {
            args.extend(["-c".into(), self.context.to_string()])
        }
        if self.threads > 0 {
            args.extend(["-t".into(), self.threads.to_string()])
        }
        if !selection.projector.is_empty() {
            args.extend(["--mmproj".into(), selection.projector.clone()])
        }
        let mut effective = json!({});
        let mut set = |name: &'static str, options: &[&str], value: Value| {
            if let Some(option) = options.iter().find(|flag| supported.contains(**flag)) {
                args.push((*option).to_string());
                if !value.is_boolean() && *option != "-fa" {
                    args.push(
                        value
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| value.to_string()),
                    );
                }
                effective[name] = value;
            } else {
                omitted.push(name)
            }
        };
        set("parallel", &["--parallel", "-np"], json!(1));
        let device = match self.backend.as_str() {
            "cpu" => "none",
            _ if !self.device.is_empty() => &self.device,
            "cuda" => "CUDA0",
            "vulkan" => "Vulkan0",
            _ => "",
        };
        if !device.is_empty() {
            set("device", &["--device", "-dev"], json!(device))
        }
        let flash: &[&str] = if self.flash == "on" {
            &["--flash-attn", "-fa"]
        } else {
            &["--flash-attn"]
        };
        set("flash_attn", flash, json!(self.flash));
        if self.flash != "off" {
            if !self.cache[0].is_empty() {
                set(
                    "cache_type_k",
                    &["--cache-type-k", "-ctk"],
                    json!(self.cache[0]),
                )
            }
            if !self.cache[1].is_empty() {
                set(
                    "cache_type_v",
                    &["--cache-type-v", "-ctv"],
                    json!(self.cache[1]),
                )
            }
        }
        if self.prompt {
            set("cache_prompt", &["--cache-prompt"], json!(true))
        } else {
            set("cache_prompt", &["--no-cache-prompt"], json!(false))
        }
        for (name, fields, n) in [
            ("ubatch", &["--ubatch-size", "-ub"][..], self.ubatch),
            ("cache_reuse", &["--cache-reuse"], self.cache_reuse),
            ("cache_ram", &["--cache-ram", "-cram"], self.cache_ram),
            (
                "ctx_checkpoints",
                &["--ctx-checkpoints", "-ctxcp"],
                self.checkpoints,
            ),
            (
                "sleep_idle_seconds",
                &["--sleep-idle-seconds"],
                self.sleep_idle,
            ),
        ] {
            if n > 0 {
                set(name, fields, json!(n))
            }
        }
        if self.context == 0 {
            set("fit", &["--fit", "-fit"], json!("on"));
            if supported.contains("--fit") || supported.contains("-fit") {
                set(
                    "fit_target",
                    &["--fit-target", "-fitt"],
                    json!(self.fit_target),
                );
                set("fit_ctx", &["--fit-ctx", "-fitc"], json!(self.floor));
            }
        }
        set(
            "reasoning_budget",
            &["--reasoning-budget"],
            json!(self.budget),
        );
        if self.metrics {
            set("metrics", &["--metrics"], json!(true))
        }
        args.extend(self.extras.clone());
        status["degraded_options"] = json!(omitted);
        status["runtime_flags_probed"] = true.into();
        status["effective_launch"] = json!({"parallel_slots":effective["parallel"],"flash_attn":effective["flash_attn"],
            "cache_type_k":effective["cache_type_k"],"cache_type_v":effective["cache_type_v"],
            "metrics":effective["metrics"]==true});
        Ok((args, status))
    }
}
