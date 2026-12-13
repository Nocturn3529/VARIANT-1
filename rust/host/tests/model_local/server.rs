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

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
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
    fs::write(format!("{pid}.argv"), args.join("\n")).unwrap();
    let mut log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("starts")
        .unwrap();
    writeln!(log, "{pid}\t{port}\t{name}").unwrap();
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
    fs::write(format!("{pid}.child"), child.id().to_string()).unwrap();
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
        }
        let mut body = vec![0; length.min(1024 * 1024)];
        reader.read_exact(&mut body).unwrap();
        let url = first.split_whitespace().nth(1).unwrap();
        let json = "application/json";
        match url {
            "/health" if name == "wait.gguf" => send(socket, r#"{"status":"loading"}"#, json),
            "/health" => send(socket, r#"{"status":"ok"}"#, json),
            "/props" => send(
                socket,
                r#"{"chat_template":"enable_thinking","n_ctx":99999,"default_generation_settings":{"n_ctx":9216}}"#,
                json,
            ),
            "/v1/models" => send(socket, &format!(r#"{{"data":[{{"id":"{alias}"}}]}}"#), json),
            "/v1/chat/completions" => {
                fs::write(format!("{pid}.request"), body).unwrap();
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
