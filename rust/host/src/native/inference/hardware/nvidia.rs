use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use variant1_execution_hosts::{
    bounded::{run_bounded, Limits},
    SpawnSpec, Transport,
};

const MAX_BYTES: usize = 64 * 1024;
const MAX_DEVICES: usize = 32;
const DEVICES: &[&str] = &[
    "--query-gpu=index,name,memory.total,memory.used,memory.free,utilization.gpu,temperature.gpu,power.draw,power.limit",
    "--format=csv,noheader,nounits",
];
const PROCESSES: &[&str] = &["pmon", "-c", "1", "-s", "u"];

#[cfg(target_os = "linux")]
fn executable() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    ["/usr/bin/nvidia-smi", "/usr/lib/wsl/lib/nvidia-smi"]
        .into_iter()
        .find_map(|candidate| {
            let path = Path::new(candidate).canonicalize().ok()?;
            if !["/usr/bin", "/usr/lib", "/usr/lib64"]
                .iter()
                .any(|dir| path.starts_with(dir))
                || path.file_name()? != "nvidia-smi"
            {
                return None;
            }
            for entry in path.ancestors() {
                let meta = entry.symlink_metadata().ok()?;
                if meta.uid() != 0 || meta.mode() & 0o022 != 0 || meta.is_symlink() {
                    return None;
                }
                if entry == path
                    && (!meta.is_file() || meta.mode() & 0o111 == 0 || meta.mode() & 0o6000 != 0)
                {
                    return None;
                }
            }
            Some(path)
        })
}

#[cfg(windows)]
fn executable() -> Option<PathBuf> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::{
        Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
        System::SystemInformation::GetSystemDirectoryW,
    };
    let mut buffer = vec![0u16; 32768];
    let size = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if size == 0 || size >= buffer.len() {
        return None;
    }
    let dir = PathBuf::from(String::from_utf16(&buffer[..size]).ok()?);
    let path = dir.join("nvidia-smi.exe");
    let file = path.symlink_metadata().ok()?;
    (dir.is_absolute()
        && file.is_file()
        && file.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
        .then_some(path)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn executable() -> Option<PathBuf> {
    None
}

fn query(
    path: &Path,
    args: &[&str],
    timeout: Duration,
    stopped: &dyn Fn() -> bool,
) -> Option<Vec<u8>> {
    let dir = path.parent()?;
    let mut env = BTreeMap::from([("LC_ALL".to_owned(), "C".to_owned())]);
    env.insert("PATH".into(), dir.to_str()?.into());
    #[cfg(windows)]
    for key in ["SystemRoot", "WINDIR"] {
        env.insert(key.into(), dir.parent()?.to_str()?.into());
    }
    let result = run_bounded(
        SpawnSpec {
            argv: std::iter::once(path.to_str()?)
                .chain(args.iter().copied())
                .map(str::to_owned)
                .collect(),
            cwd: dir.to_str()?.to_owned(),
            env,
            shell: false,
            transport: Transport::Pipe,
            cols: 0,
            rows: 0,
        },
        &[],
        &Limits {
            timeout,
            max_stdout_bytes: MAX_BYTES,
            max_stderr_bytes: 2048,
            terminate_on_overflow: true,
        },
        stopped,
    )
    .ok()?;
    (result.returncode == 0
        && !result.cancelled
        && !result.timed_out
        && !result.output_limit_exceeded())
    .then_some(result.stdout)
}

fn metric(text: &str, max: f64) -> Option<f64> {
    text.parse().ok().filter(|v| (0.0..=max).contains(v))
}

fn device(line: &str) -> Option<(u32, Value)> {
    let mut columns = line.split(',').map(str::trim);
    let index: u32 = columns.next()?.parse().ok()?;
    let name = columns.next()?;
    if name.is_empty()
        || name.len() > 160
        || name.chars().any(char::is_control)
        || variant1_runtime::display::text(&json!(name), 160, false) != name
    {
        return None;
    }
    let memory = |v: &str| v.parse::<u64>().ok().filter(|n| *n <= 1 << 30);
    let total = memory(columns.next()?);
    let used = memory(columns.next()?).filter(|n| total.is_none_or(|t| *n <= t));
    let free = memory(columns.next()?).filter(|n| total.is_none_or(|t| *n <= t));
    let utilization = metric(columns.next()?, 100.);
    let temperature = metric(columns.next()?, 250.);
    let draw = metric(columns.next()?, 1e6);
    let limit = metric(columns.next()?, 1e6);
    if columns.next().is_some() {
        return None;
    }
    Some((
        index,
        json!({
            "index":index,"name":name,"vram_total_mb":total,"vram_used_mb":used,"vram_free_mb":free,
            "utilization_pct":utilization,"temperature_c":temperature,"power_draw_w":draw,
            "power_limit_w":limit,"variant1_utilization_pct":utilization.filter(|v| *v == 0.)
        }),
    ))
}

fn shares(devices: &mut BTreeMap<u32, Value>, owned: &BTreeMap<u32, &'static str>, text: &str) {
    let mut seen = BTreeSet::new();
    for line in text.lines() {
        let mut fields = line.split_ascii_whitespace();
        let (Some(index), Some(pid), Some(_), Some(sm)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (Ok(index), Ok(pid)) = (index.parse::<u32>(), pid.parse::<u32>()) else {
            continue;
        };
        let Some(row) = devices.get_mut(&index) else {
            continue;
        };
        let (Some(total), Some(share)) = (row["utilization_pct"].as_f64(), metric(sm, 100.)) else {
            continue;
        };
        if !owned.contains_key(&pid) {
            if row["variant1_utilization_pct"].is_null() {
                row["variant1_utilization_pct"] = 0.0.into();
            }
        } else if seen.insert((index, pid)) {
            let previous = row["variant1_utilization_pct"].as_f64().unwrap_or_default();
            row["variant1_utilization_pct"] = (previous + share).min(total).into();
        }
    }
}

fn read(
    owned: &BTreeMap<u32, &'static str>,
    mut fetch: impl FnMut(&[&str]) -> Option<Vec<u8>>,
) -> Vec<Value> {
    let Some(data) = fetch(DEVICES).filter(|b| b.len() <= MAX_BYTES) else {
        return vec![];
    };
    let Ok(text) = std::str::from_utf8(&data) else {
        return vec![];
    };
    let mut devices = BTreeMap::new();
    for (index, row) in text.lines().filter_map(device) {
        if devices.len() == MAX_DEVICES {
            break;
        }
        devices.entry(index).or_insert(row);
    }
    if !owned.is_empty()
        && devices
            .values()
            .any(|row| row["utilization_pct"].as_f64().is_some_and(|n| n > 0.))
    {
        if let Some(data) = fetch(PROCESSES).filter(|b| b.len() <= MAX_BYTES) {
            if let Ok(text) = std::str::from_utf8(&data) {
                shares(&mut devices, owned, text);
            }
        }
    }
    devices.into_values().collect()
}

pub(super) fn sample(
    owned: &BTreeMap<u32, &'static str>,
    stopped: impl Fn() -> bool,
) -> Vec<Value> {
    if stopped()
        || ["CUDA_VISIBLE_DEVICES", "NVIDIA_VISIBLE_DEVICES"]
            .iter()
            .any(|key| std::env::var_os(key).is_some_and(|value| value != "all"))
    {
        return vec![];
    }
    let Some(path) = executable() else {
        return vec![];
    };
    let deadline = Instant::now() + Duration::from_millis(1500);
    read(owned, |args| {
        let timeout = deadline.checked_duration_since(Instant::now())?;
        query(&path, args, timeout, &|| {
            stopped() || Instant::now() >= deadline
        })
    })
}

#[cfg(test)]
mod tests;
