use serde_json::{json, Value};
use std::sync::LazyLock;

pub(super) static RUN_COMMAND: LazyLock<Value> = LazyLock::new(|| {
    let (shell, command, schema) = if cfg!(windows) {
        (
            "PowerShell",
            "PowerShell script to execute.",
            "variant1.schema.ae1285f0a5febb5e",
        )
    } else {
        (
            "/bin/sh",
            "/bin/sh command to execute.",
            "variant1.schema.2a82f1bca6379bbe",
        )
    };
    let description = format!(
        "Run a {shell} command with same-user full filesystem access and return stdout, stderr, and \
            exit code. The selected chat project is the default cwd. Ordinary nonzero exits are \
            structured results; set check=true only when raising is intentionally useful. The default \
            mode=once waits for command exit and applies the command timeout. A timeout raises \
            command_timeout with the recorded process ID, state, and exit code. In Python, its result \
            is a mapping: result['exit_code'], result['stdout'], result['stderr'], and \
            result['process']; use those keys instead of attribute access. result['cwd'] records the \
            launch directory. result['cwd_within_project'] reports its relation to the active project \
            when known. Its result includes a process handle; children deliberately launched in the \
            background remain owned and controllable after the command exits. For \
            applications/services that should remain running, use mode=process and set cwd to their \
            working directory. Set mode=terminal or mode=process to receive a fluent durable handle; \
            that handle is the process/terminal itself, not a command-result wrapper. Call \
            handle.inspect() for observed state and handle.read() for bounded output; use \
            mode=terminals or mode=processes to reconnect. Compare process handles by handle.id. \
            Process wait(exit) waits for the owned tree, including children after launcher exit. \
            Continued reads, input, signals, waits, and cleanup live on returned handles. Ordinary Git \
            is composed with shell commands; review/workspace own higher-level durable \
            semantics."
    );
    let mut descriptor = json!({
        "alias": "run_command",
        "namespace": "tools",
        "projection": "seeds",
        "bundle": "",
        "condition": "",
        "tool_name": "run_command",
        "capability_id": "run_command",
        "handler_revision": "variant1.rust.run-command-handler.v1",
        "effect_class": "external_side_effect",
        "parallel_safe": false,
        "idempotency": "none",
        "touches_desktop": false,
        "may_return_secrets": false,
        "default_deadline_ms": 0,
        "result_projection": "typed-content-v1",
        "when": "",
        "avoid": "",
        "signature": "run_command(command=None, mode='once', cwd=None, timeout=120, check=False, argv=None, environment=None, environment_profile_id=None, profile=None, cols=None, rows=None, restart='never', max_attempts=1, restart_delay_s=0.25, health_check=None, force_pipe_fallback=None, limit=None, idempotency_key=None)",
        "qualified_alias": "tools.run_command",
        "schema_revision": schema,
        "description": description,
    });
    descriptor["params"] = json!({
            "command": {"type":"string","required":false,"desc":command},
            "mode": {"type":"string","required":false,"default":"once","enum":["once","process","processes","terminal","terminals"],"desc":"once waits for command exit and returns a result with its process handle; process starts an owned app/service; terminal starts an interactive handle; terminals/processes reconnect. Owned children can outlive their launcher."},
            "cwd": {"type":"string","required":false,"desc":"Working directory. Relative paths start from the current project root."},
            "timeout": {"type":"number","required":false,"default":120,"minimum":0,"maximum":600,"desc":"Seconds before termination (default 120, max 600)."},
            "check": {"type":"boolean","required":false,"default":false,"desc":"For mode=once, raise on an ordinary nonzero exit when true. Default false returns stdout, stderr, and exit_code for recovery."},
            "argv": {"type":"array","required":false,"items":{"type":"string"},"desc":"Exact argv for one-shot, terminal, or process mode. Use instead of command, or pass command as the program and argv as its arguments."},
            "environment": {"type":"object","required":false},
            "environment_profile_id": {"type":"string","required":false},
            "profile": {"type":"string","required":false},
            "cols": {"type":"integer","required":false,"minimum":2,"maximum":1000},
            "rows": {"type":"integer","required":false,"minimum":1,"maximum":500},
            "restart": {"type":"string","required":false,"default":"never","enum":["never","on_failure","always"]},
            "max_attempts": {"type":"integer","required":false,"default":1,"minimum":1,"maximum":100},
            "restart_delay_s": {"type":"number","required":false,"default":0.25,"minimum":0,"maximum":60},
            "health_check": {"type":"object","required":false},
            "force_pipe_fallback": {"type":"boolean","required":false},
            "limit": {"type":"integer","required":false,"minimum":1,"desc":"Requested maximum records for mode=processes or mode=terminals (default 50, capped at 200). This is a listing count, not a command-output character limit."},
            "idempotency_key": {"type":"string","required":false},
    });
    descriptor
});

pub(super) static PROCESS_METHODS: LazyLock<Value> = LazyLock::new(|| {
    json!([
        {"name":"refresh","control":false,"description":"Return a new process handle: handle = handle.refresh(). Use the returned handle for later effects; the old handle stays unchanged.","params":[],"returns":"object"},
        {"name":"inspect","control":false,"description":"Return the durable process descriptor.","params":[],"returns":"object"},
        {"name":"read","control":false,"description":"Read bounded process logs after a cursor.","params":[{"name":"after_cursor","type":"int","required":false,"default":0},{"name":"max_bytes","type":"int","required":false,"default":65536},{"name":"max_frames","type":"int","required":false,"default":200},{"name":"prefer_artifact_refs","type":"bool","required":false,"default":false}],"returns":"object"},
        {"name":"write","control":true,"description":"Queue stdin; inspect input_writes for delivery or backpressure.","params":[{"name":"data","type":"str","required":true}],"returns":"object"},
        {"name":"signal","control":true,"description":"Request a signal. Retain the returned handle; metadata.signal_receipt reports acceptance, not observed effect. Windows pipe processes cannot receive console interrupts; use stop() for tree termination.","params":[{"name":"name","type":"str","required":false,"default":"interrupt"}],"returns":"object"},
        {"name":"wait","control":false,"description":"Wait for a process condition.","params":[{"name":"condition","type":"str","required":false,"default":"exit"},{"name":"timeout","type":"float","required":false,"default":0}],"returns":"object"},
        {"name":"stop","control":true,"description":"Stop the process tree.","params":[{"name":"force","type":"bool","required":false,"default":true}],"returns":"object"},
    ])
});

pub(super) static TERMINAL_METHODS: LazyLock<Value> = LazyLock::new(|| {
    json!([
        {"name":"refresh","control":false,"description":"Return a new terminal handle: handle = handle.refresh(). Use the returned handle for later effects; the old handle stays unchanged.","params":[],"returns":"object"},
        {"name":"inspect","control":false,"description":"Return the durable terminal descriptor.","params":[],"returns":"object"},
        {"name":"read","control":false,"description":"Read bounded terminal output after a cursor.","params":[{"name":"after_cursor","type":"int","required":false,"default":0},{"name":"max_bytes","type":"int","required":false,"default":65536},{"name":"max_frames","type":"int","required":false,"default":200},{"name":"prefer_artifact_refs","type":"bool","required":false,"default":false}],"returns":"object"},
        {"name":"write","control":true,"description":"Queue raw terminal input; use carriage return for Enter on Windows. Inspect input_writes for delivery or backpressure.","params":[{"name":"data","type":"str","required":true}],"returns":"object"},
        {"name":"resize","control":true,"description":"Resize the terminal. Retain the returned handle. Its metadata.resize_receipt reports support and the previous, requested, and effective sizes.","params":[{"name":"cols","type":"int","required":true},{"name":"rows","type":"int","required":true}],"returns":"object"},
        {"name":"signal","control":true,"description":"Request a signal. Retain the returned handle; its metadata.signal_receipt reports acceptance, not observed effect. Read or wait to verify.","params":[{"name":"name","type":"str","required":false,"default":"interrupt"}],"returns":"object"},
        {"name":"wait","control":false,"description":"Wait for terminal completion.","params":[{"name":"timeout","type":"float","required":false,"default":0}],"returns":"object"},
        {"name":"detach","control":false,"description":"Detach without stopping the terminal.","params":[],"returns":"object"},
        {"name":"close","control":true,"description":"Close the terminal.","params":[{"name":"force","type":"bool","required":false,"default":true}],"returns":"object"},
    ])
});
