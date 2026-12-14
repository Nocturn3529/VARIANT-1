use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{self, Command},
    thread::sleep,
    time::Duration,
};

fn send(mut socket: TcpStream, payload: &str, mime: &str) {
    write!(socket,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\r\n{payload}",payload.len()).ok();
}

fn gateway(mut socket: TcpStream, case: &str) {
    let mut log = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open("gateway.calls")
        .unwrap();
    writeln!(log, "{case}").unwrap();
    match case {
        "timings" | "reported" | "limited" | "failed-timings" | "cancelled-timings" => {
            let usage = match case {
                "reported" => {
                    r#"{"prompt_tokens":15,"completion_tokens":5,"total_tokens":20,"cost_usd":0.00015}"#
                }
                "limited" => r#"{"prompt_tokens":12,"total_tokens":13,"cost_usd":0}"#,
                _ => "null",
            };
            let reason = match case {
                "failed-timings" => "length",
                "cancelled-timings" => "aborted",
                _ => "stop",
            };
            let timings = r#"{"prompt_n":8,"cache_n":2,"predicted_n":4,"prompt_per_second":40,"predicted_per_second":5,"extra":"private"}"#;
            let frame = format!(
                r#"{{"choices":[{{"delta":{{"content":"measured"}},"finish_reason":"{reason}"}}],"usage":{usage},"timings":{timings}}}"#
            );
            send(
                socket,
                &format!("data: {frame}\n\ndata: [DONE]\n\n"),
                "text/event-stream",
            );
        }
        "error" => {
            let _ = write!(
                socket,
                "HTTP/1.1 503 Busy\r\nConnection: close\r\nContent-Length: 12\r\n\r\nprivate busy"
            );
        }
        "redirect" => {
            let _ = write!(
                socket,
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: /exit\r\nContent-Length: 0\r\n\r\n"
            );
        }
        "lost" => (),
        "reply" => send(
            socket,
            r#"{"choices":[{"message":{"role":"assistant","content":"private reply"}}],"usage":{"prompt_tokens":4,"completion_tokens":3}}"#,
            "application/json",
        ),
        _ => {
            let data = "data: {\"choices\":[{\"delta\":{\"content\":\"東京\"}}]}\r\n\r\n";
            let tail="data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n";
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\n\r\n"
            );
            let n = data.find('東').unwrap() + 1;
            let _ = socket.write_all(&data.as_bytes()[..n]);
            let _ = socket.flush();
            sleep(Duration::from_millis(20));
            let _ = socket.write_all(&data.as_bytes()[n..]);
            let _ = socket.flush();
            if case == "hold" {
                for _ in 0..1000 {
                    if Path::new("resume").exists() {
                        break;
                    }
                    sleep(Duration::from_millis(10));
                }
            }
            if case != "truncated" {
                let _ = socket.write_all(tail.as_bytes());
            }
        }
    }
}

fn counter(mut socket: TcpStream, case: &str, url: &str, body: Vec<u8>) {
    let step = match url {
        "/v1/chat/completions/input_tokens" => "native",
        "/apply-template" => "template",
        "/tokenize" => "tokens",
        _ => unreachable!(),
    };
    let mut log = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open("counter.calls")
        .unwrap();
    writeln!(log, "{step}").unwrap();
    fs::write(format!("{step}.request"), body).unwrap();
    let json = "application/json";
    match (step, case) {
        ("native", "hold") => {
            for _ in 0..1000 {
                if Path::new("counter.release").exists() {
                    break;
                }
                sleep(Duration::from_millis(5));
            }
            send(socket, r#"{"input_tokens":422}"#, json)
        }
        ("native", "oversize") => send(socket, r#"{"input_tokens":4353}"#, json),
        ("native", "legacy" | "legacy-oversize" | "flat") | ("template", "flat") => {
            let _ = write!(
                socket,
                "HTTP/1.1 404 Missing\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
            );
        }
        ("native", "invalid") => send(socket, r#"{"input_tokens":true}"#, json),
        ("native", "duplicate") => send(socket, r#"{"input_tokens":10500,"input_tokens":1}"#, json),
        ("native", "redirect") => {
            let _ = write!(socket, "HTTP/1.1 307 Temporary Redirect\r\nLocation: /exit\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
        }
        ("native", _) => send(socket, r#"{"input_tokens":4352}"#, json),
        ("template", _) => send(socket, r#"{"prompt":"rendered locally Ω"}"#, json),
        ("tokens", _) => {
            let n = if case == "legacy-oversize" {
                4353
            } else {
                4300
            };
            send(
                socket,
                &format!("{{\"tokens\":[{}1]}}", "1,".repeat(n - 1)),
                json,
            );
        }
        _ => unreachable!(),
    }
}

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--version") {
        println!("version: 10679 (local test server)");
        return;
    }
    let record = !Path::new("../manifest.json").is_file();
    if args.first().is_some_and(|arg| arg == "--child") {
        sleep(Duration::from_secs(90));
        return;
    }
    if args.first().is_some_and(|arg| arg == "--help") {
        if Path::new("stall_probe").exists() {
            fs::write("probe.pid", process::id().to_string()).unwrap();
            sleep(Duration::from_secs(90));
            return;
        }
        println!("--host --port --alias -np --flash-attn -ctk -ctv --device -fit -fitc --fit-target --metrics --reasoning-budget --cache-prompt");
        return;
    }
    let value = |key: &str| args[args.iter().position(|s| s == key).unwrap() + 1].as_str();
    let host = value("--host");
    assert_eq!(host, "127.0.0.1");
    let port = value("--port").parse::<u16>().unwrap();
    let name = Path::new(value("-m"))
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    assert!(env::vars_os().all(|(k, _)| !k.to_string_lossy().starts_with("VARIANT1_")));
    let pid = process::id();
    if record {
        fs::write(format!("{pid}.argv"), args.join("\n")).unwrap();
        let mut log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("starts")
            .unwrap();
        writeln!(log, "{pid}\t{port}\t{name}").unwrap();
    }
    if name == "abort.gguf" {
        process::exit(8)
    }
    let alias = if name == "wrong.gguf" {
        "incorrect-model"
    } else {
        value("--alias")
    };
    let listener = TcpListener::bind((host, port)).unwrap();
    let mut child = Command::new(env::current_exe().unwrap())
        .arg("--child")
        .spawn()
        .unwrap();
    if record {
        fs::write(format!("{pid}.child"), child.id().to_string()).unwrap();
    }
    if name == "drain.gguf" {
        std::io::stdout().write_all(&vec![b'x'; 524288]).unwrap();
        std::io::stderr().write_all(&vec![b'y'; 524288]).unwrap();
    }
    for socket in listener.incoming() {
        let socket = socket.unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&socket);
        let mut first = String::new();
        if reader.read_line(&mut first).unwrap_or_default() == 0 {
            continue;
        }
        let mut length = 0usize;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or_default() == 0 || line.trim().is_empty() {
                break;
            }
            if let Some(len) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = len.trim().parse().unwrap();
            }
            if line.to_ascii_lowercase().starts_with("authorization:")
                || line.to_ascii_lowercase().starts_with("cookie:")
            {
                fs::write("unexpected-headers", "true").unwrap();
            }
        }
        let mut body = vec![0; length.min(1024 * 1024)];
        reader.read_exact(&mut body).unwrap();
        let url = first.split_whitespace().nth(1).unwrap();
        let json = "application/json";
        match url {
            "/health" if name == "wait.gguf" => send(socket, r#"{"status":"loading"}"#, json),
            "/health" => send(socket, r#"{"status":"ok"}"#, json),
            "/props" if name == "tiny.gguf" => send(
                socket,
                r#"{"default_generation_settings":{"n_ctx":2048}}"#,
                json,
            ),
            "/props" => send(
                socket,
                r#"{"chat_template":"enable_thinking","n_ctx":99999,"default_generation_settings":{"n_ctx":9216}}"#,
                json,
            ),
            "/v1/models" => send(socket, &format!(r#"{{"data":[{{"id":"{alias}"}}]}}"#), json),
            "/v1/chat/completions/input_tokens" | "/apply-template" | "/tokenize"
                if Path::new("counter.case").is_file() =>
            {
                let case = fs::read_to_string("counter.case").unwrap();
                counter(socket, &case, url, body);
            }
            "/tokenize" => {
                fs::write("tokens.request", body).unwrap();
                send(socket, r#"{"tokens":[12,14,44]}"#, json);
            }
            "/v1/chat/completions" => {
                fs::write(format!("{pid}.request"), body).unwrap();
                if let Ok(case) = fs::read_to_string("gateway.case") {
                    gateway(socket, &case);
                    continue;
                }
                send(socket,"data: {\"choices\":[{\"delta\":{\"content\":\"local reply\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n","text/event-stream")
            }
            "/exit" => {
                send(socket, "{}", json);
                process::exit(17)
            }
            _ => send(socket, "{}", json),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}
