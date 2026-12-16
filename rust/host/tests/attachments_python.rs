use base64::{engine::general_purpose::STANDARD, Engine};
use image::GenericImageView;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use variant1_host::sessions::SessionStore;

const SCRIPT: &str = r#"
import asyncio, base64, io, json
from dataclasses import asdict
from pathlib import Path
from PIL import Image
from agent_engine.sqlite_snapshot_store import SQLiteRunSnapshotStore
from agent_engine.state import new_run_state
from browser_fabric.deck_tabs import resolve_tab_references
from chat_attachments import parse_chat_attachments, display_user_message, validate_chat_attachments
from chat_turn_plan import build_attachment_plan
from chat_sessions import build_chat_sessions
from transcript_economy import COMPACT_SUMMARY_MARKER

import os
root = Path(os.environ['VARIANT1_DATA_DIR'])
assert root.samefile(Path.cwd())
sessions = build_chat_sessions()
sid = sessions.create_session('Attachment parity')
stage = root/'attachments/chat'
small,large = root/'plan.txt',root/'large.txt'
small.write_bytes('Zażółć\r\nparty\r東京'.encode())
large.write_bytes(b'x' * 12289)
pic = root/'screenshot'
Image.new('RGB',(48,32),(1,2,3)).save(pic,'PNG')
jpeg = io.BytesIO()
exif = Image.Exif()
exif[274] = 6
Image.new('RGB',(60,30),(50,100,80)).save(jpeg,'JPEG',exif=exif)
enc = lambda raw: base64.b64encode(raw).decode()
data = enc(pic.read_bytes())
image = dict(name='chart.png',kind='image',data='data:image/png;base64,'+data)
tab = dict(kind='browser_tab',owner_chat_id=sid,tab_id='url:tab-123',title='Hello Ω',url='https://example.test/')
cases = []
async def compare(text,files,refs=None,inventory=None):
    validate_chat_attachments(files)
    images,suffix = parse_chat_attachments(files,staging_root=str(stage))
    if refs:
        async def request(command,timeout):
            assert command == dict(action='tabs',owner_chat_id=sid)
            return inventory
        notes = await resolve_tab_references(refs,sid,request=request)
        suffix += ('\n\n' if suffix else '') + notes
    plan = build_attachment_plan(text=text,attachment_text=suffix,images=images,
                                 display_user_message=display_user_message)
    sessions.append_messages(sid,[dict(role='user',text=plan.display_text,attachments=list(plan.display_attachments)),
                                  dict(role='assistant',text='ok')])
    display = sessions.get_session(sid)['messages'][-2]
    expected = []
    for item in images:
        with Image.open(io.BytesIO(base64.b64decode(item['data_b64']))) as im:
            expected.append([item['media_type'],*im.size])
    cases.append(dict(text=text,files=files,refs=refs,inventory=inventory,model=plan.model_text,
                      images=expected,display=display))
async def run():
    await compare('  check  ',[dict(name='one-long-name.txt',text='☀️\nsecond line')])
    await compare('',[dict(kind='text',name='empty.txt',text='')])
    await compare('read',[dict(path=str(small),kind='text',text='fallback ignored'),
                          dict(path=str(large),kind='text',text='fallback ignored')])
    await compare('stage',[dict(name='data log.txt',kind='file',text='µ'*7000)])
    await compare('',[image])
    await compare('inspect',[dict(kind='path',path=str(pic),name=pic.name),dict(image,path=str(root/'missing.png'))])
    await compare('inspect',[dict(name='exif.jpg',kind='image',data=enc(jpeg.getvalue()))])
    await compare('bad',[dict(kind='image',name='bad.png',data='AA%%')])
    await compare('look',[image]*5)
    await compare('tab',[image],[tab],dict(ok=True,tabs=[tab]))
    await compare('moved',[],[tab],dict(tabs=[dict(tab,title='Changed')]))
asyncio.run(run())
history = sessions.canonical_context(sid)
route = dict(mode='cloud',provider='test',model='m',wire_identity='route')
state = new_run_state(source='chat',title='projection',goal='read',thread_id='thread',run_id='run')
projected=[dict(m) for m in history['messages']]
projected[1].update(content=COMPACT_SUMMARY_MARKER+'\nsummary',
    variant1_compaction=True,variant1_compaction_revision=2)
projected[0].update(content=projected[0]['content']+'private-suffix',
                    variant1_host_context_suffix_chars=len('private-suffix'))
bad_image=dict(type='image_url',image_url=dict(url='https://private.invalid/not-for-replay'))
projected[2:2]=[
    dict(role='assistant',content='',tool_calls=[
        dict(id='call',type='function',function=dict(name='ipython',arguments='{"code":"2"}'))]),
    dict(role='tool',content='2',tool_call_id='call',attachments=[bad_image]),
    dict(role='user',content=[bad_image]),
    dict(role='user',content=[dict(type='document',data='private-document')])]
state.update(chat_id=sid,status='completed',output=dict(transcript_committed=True),
             host_context_extents_revision=1,messages=projected)
store=SQLiteRunSnapshotStore()
cursor = store.commit_boundary_sync(state,completed_node='finalize',next_node='end',expected_head_sequence=None)
reference=dict(**asdict(cursor),run_id='run',host_context_extents_revision=1)
assert sessions.set_native_context_projection(sid,reference,source_cursor=history['cursor'],model_route=route)
(root/'expected.json').write_text(json.dumps(dict(sid=sid,route=route,cases=cases)),encoding='utf-8')
"#;

fn oracle(root: &Path) -> Value {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()
        .unwrap();
    let python = std::env::var_os("VARIANT1_TEST_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            backend.join(if cfg!(windows) {
                ".venv/Scripts/python.exe"
            } else {
                ".venv/bin/python"
            })
        });
    let mut child = Command::new(python);
    child.current_dir(root).env_clear();
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "TMPDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            child.env(key, value);
        }
    }
    let output = child
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("VARIANT1_DATA_DIR", root)
        .env("VARIANT1_CONFIG", root.join("config"))
        .env("VARIANT1_SECRETSTORE_KEY", root.join("secretstore.key"))
        .env("PYTHONPATH", &backend)
        .args(["-B", "-X", "utf8", "-c", SCRIPT])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&fs::read(root.join("expected.json")).unwrap()).unwrap()
}

#[test]
#[ignore = "requires the backend Python environment with FTS5 and Pillow"]
fn compares_python_inputs_and_reads_real_history_without_trusting_ephemeral_payloads() {
    for key in [
        "VARIANT1_CONVERSATION_DB",
        "VARIANT1_AGENT_SNAPSHOT_DB",
        "VARIANT1_AGENT_SNAPSHOT_DIR",
    ] {
        assert!(std::env::var_os(key).is_none(), "unset {key}");
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let expected = oracle(&root);
    let sid = expected["sid"].as_str().unwrap();
    let store = SessionStore::open(&root).unwrap();
    let head = store.head(sid).unwrap();
    let messages = store.get(sid).unwrap().unwrap()["messages"].take();
    for (n, case) in expected["cases"].as_array().unwrap().iter().enumerate() {
        let mut input = store
            .prepare_chat_input(&head, case["text"].as_str().unwrap(), &case["files"])
            .unwrap();
        input
            .add_tab_references(sid, &case["refs"], &case["inventory"])
            .unwrap();
        let display = &case["display"];
        assert_eq!(display["text"], input.display_text, "display {n}");
        for key in ["attachments", "references", "text"] {
            assert_eq!(display[key], messages[2 * n][key], "projection {n} {key}");
        }
        let mut sizes = Vec::new();
        let text = if let Some(parts) = input.content.as_array() {
            for block in &parts[1..] {
                let data = block["image_url"]["url"].as_str().unwrap();
                let (mime, b64) = data
                    .strip_prefix("data:")
                    .unwrap()
                    .split_once(";base64,")
                    .unwrap();
                let bytes = STANDARD.decode(b64).unwrap();
                let (w, h) = image::load_from_memory(&bytes).unwrap().dimensions();
                sizes.push(json!([mime, w, h]));
            }
            &parts[0]["text"]
        } else {
            &input.content
        };
        if case["refs"].is_array() && case["files"] == json!([]) {
            // The Python tab-only note currently touches the last word in the composer.
            let model = case["model"].as_str().unwrap();
            let prefix = case["text"].as_str().unwrap();
            let note = model.strip_prefix(prefix).unwrap();
            assert!(note.starts_with("[Mentioned browser tab "));
            assert_eq!(*text, format!("{prefix}\n\n{note}"));
        } else {
            assert_eq!(*text, case["model"], "provider prompt {n}");
        }
        assert_eq!(json!(sizes), case["images"], "observations {n}");
        let mut files = Vec::new();
        let mut refs = Vec::new();
        for chip in input.attachments {
            if chip["kind"] == "browser_tab" {
                refs.push(json!({"tab_id":chip["tab_id"],"title":chip["title"],"url":chip["url"]}));
            } else {
                files.push(chip);
            }
        }
        assert_eq!(
            files,
            display["attachments"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
            "file labels {n}"
        );
        assert_eq!(
            refs,
            display["references"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
            "references {n}"
        );
    }
    let view = store
        .provider_projection(&head, &expected["route"])
        .unwrap();
    assert_eq!(view["projection"], "native_snapshot");
    assert_eq!(
        view["messages"][3],
        json!({"role":"tool","tool_call_id":"call","content":"2"})
    );
    assert!(!view.to_string().contains("private"));
    assert!(!view.to_string().contains("base64"));
}
